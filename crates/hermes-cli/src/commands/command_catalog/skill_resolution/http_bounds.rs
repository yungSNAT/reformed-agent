const REGISTRY_ERROR_BODY_MAX_BYTES: usize = 64 * 1024;
const REGISTRY_MANIFEST_MAX_BYTES: usize = 4 * 1024 * 1024;
const REGISTRY_SKILL_FILE_MAX_BYTES: usize = 4 * 1024 * 1024;
const REGISTRY_ARCHIVE_MAX_BYTES: usize = 32 * 1024 * 1024;
const REGISTRY_PREALLOC_CAP_BYTES: usize = 64 * 1024;
const REGISTRY_DEFAULT_TIMEOUT: Duration = Duration::from_secs(25);
const REGISTRY_DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(40);

struct GitHubSkillFetchEndpoints<'a> {
    raw_base: &'a str,
    api_base: &'a str,
    api_request: fn(&reqwest::Client, &str, &str) -> reqwest::RequestBuilder,
}

async fn read_bounded_http_bytes_raw(
    mut resp: reqwest::Response,
    max_bytes: usize,
) -> Result<Bytes, String> {
    if resp
        .content_length()
        .is_some_and(|len| len > max_bytes as u64)
    {
        return Err(format!(
            "response exceeded maximum size of {max_bytes} bytes"
        ));
    }
    let initial_cap = resp
        .content_length()
        .and_then(|len| usize::try_from(len).ok())
        .map_or(0, |len| len.min(REGISTRY_PREALLOC_CAP_BYTES).min(max_bytes));
    let mut body = Vec::with_capacity(initial_cap);
    while let Some(chunk) = resp.chunk().await.map_err(|err| err.to_string())? {
        if chunk.len() > max_bytes.saturating_sub(body.len()) {
            return Err(format!(
                "response exceeded maximum size of {max_bytes} bytes"
            ));
        }
        body.extend_from_slice(&chunk);
    }
    Ok(Bytes::from(body))
}

async fn read_bounded_http_json_raw<T: serde::de::DeserializeOwned>(
    resp: reqwest::Response,
    max_bytes: usize,
) -> Result<T, String> {
    let bytes = read_bounded_http_bytes_raw(resp, max_bytes).await?;
    serde_json::from_slice(&bytes).map_err(|err| err.to_string())
}

async fn read_bounded_registry_bytes(
    resp: reqwest::Response,
    max_bytes: usize,
    err_prefix: &str,
) -> Result<Bytes, AgentError> {
    read_bounded_http_bytes_raw(resp, max_bytes)
        .await
        .map_err(|err| AgentError::Config(format!("{err_prefix}: {err}")))
}

async fn read_bounded_registry_json<T: serde::de::DeserializeOwned>(
    resp: reqwest::Response,
    max_bytes: usize,
    err_prefix: &str,
) -> Result<T, AgentError> {
    read_bounded_http_json_raw(resp, max_bytes)
        .await
        .map_err(|err| AgentError::Config(format!("{err_prefix}: {err}")))
}

async fn read_bounded_http_error_body(mut resp: reqwest::Response, max_bytes: usize) -> String {
    let mut buf = Vec::new();
    let mut truncated = false;
    while let Ok(Some(chunk)) = resp.chunk().await {
        let remaining = max_bytes.saturating_sub(buf.len());
        if chunk.len() > remaining {
            buf.extend_from_slice(&chunk[..remaining]);
            truncated = true;
            break;
        }
        buf.extend_from_slice(&chunk);
    }
    let mut text = String::from_utf8_lossy(&buf).into_owned();
    if truncated {
        text.push_str("...[truncated]");
    }
    text
}

async fn fetch_github_skill_file(
    client: &reqwest::Client,
    source: &ResolvedSkillSource,
    endpoints: &GitHubSkillFetchEndpoints<'_>,
    entry_path: &str,
    rel_path: &str,
) -> Result<Bytes, AgentError> {
    let encoded_path = entry_path
        .split('/')
        .map(urlencoding::encode)
        .collect::<Vec<_>>()
        .join("/");
    let raw_url = format!(
        "{}/{}/{}/{encoded_path}",
        endpoints.raw_base, source.repo, source.branch
    );
    let raw_resp = client
        .get(&raw_url)
        .header("User-Agent", "reformed-agent")
        .timeout(REGISTRY_DEFAULT_TIMEOUT)
        .send()
        .await;
    match raw_resp {
        Ok(resp) if resp.status().is_success() => {
            read_bounded_registry_bytes(resp, REGISTRY_SKILL_FILE_MAX_BYTES, "Invalid file payload")
                .await
        }
        _ => {
            fetch_github_skill_file_via_api(client, source, endpoints, &encoded_path, rel_path)
                .await
        }
    }
}

async fn fetch_github_skill_file_via_api(
    client: &reqwest::Client,
    source: &ResolvedSkillSource,
    endpoints: &GitHubSkillFetchEndpoints<'_>,
    encoded_path: &str,
    rel_path: &str,
) -> Result<Bytes, AgentError> {
    let api_url = format!(
        "{}/repos/{}/contents/{encoded_path}?ref={}",
        endpoints.api_base,
        source.repo,
        urlencoding::encode(&source.branch)
    );
    let resp = (endpoints.api_request)(client, &api_url, "application/vnd.github.v3.raw")
        .timeout(REGISTRY_DEFAULT_TIMEOUT)
        .send()
        .await
        .map_err(|e| AgentError::Config(format!("GitHub file download failed: {e}")))?;
    if !resp.status().is_success() {
        let status = resp.status();
        let body = read_bounded_http_error_body(resp, REGISTRY_ERROR_BODY_MAX_BYTES).await;
        return Err(AgentError::Config(format!(
            "Failed to download {rel_path} from {} ({status}): {body}",
            source.repo
        )));
    }
    read_bounded_registry_bytes(resp, REGISTRY_SKILL_FILE_MAX_BYTES, "Invalid file payload").await
}

fn resolve_clawhub_version_tag(
    version_hint: Option<&str>,
    latest_version: &str,
    slug: &str,
) -> Result<String, AgentError> {
    if let Some(hint) = version_hint.map(str::trim).filter(|v| !v.is_empty()) {
        return Ok(hint.to_string());
    }
    let latest = latest_version.trim();
    if !latest.is_empty() {
        return Ok(latest.to_string());
    }
    Err(AgentError::Config(format!(
        "No ClawHub version available for '{slug}'."
    )))
}

async fn fetch_clawhub_version(
    client: &reqwest::Client,
    registry: &str,
    slug: &str,
    version_hint: Option<&str>,
) -> Result<String, AgentError> {
    let detail_url = format!("{registry}/skills/{slug}");
    let detail = client
        .get(&detail_url)
        .header("Accept", "application/json")
        .header("User-Agent", "Mozilla/5.0 reformed-agent")
        .timeout(REGISTRY_DEFAULT_TIMEOUT)
        .send()
        .await
        .map_err(|e| AgentError::Config(format!("ClawHub detail request failed: {e}")))?;
    if !detail.status().is_success() {
        let status = detail.status();
        let body = read_bounded_http_error_body(detail, REGISTRY_ERROR_BODY_MAX_BYTES).await;
        return Err(AgentError::Config(format!(
            "ClawHub detail lookup failed for '{slug}' ({status}): {body}"
        )));
    }
    let payload = read_bounded_registry_json::<ClawHubSkillDetailResponse>(
        detail,
        REGISTRY_MANIFEST_MAX_BYTES,
        "Invalid ClawHub detail payload",
    )
    .await?;
    resolve_clawhub_version_tag(version_hint, &payload.latest_version.version, slug)
}

async fn download_clawhub_archive_attempt(
    client: &reqwest::Client,
    download_url: &str,
    slug: &str,
    version: &str,
) -> Result<Option<Vec<(String, Bytes)>>, AgentError> {
    let resp = client
        .get(download_url)
        .header("Accept", "*/*")
        .header("User-Agent", "Mozilla/5.0 reformed-agent")
        .timeout(REGISTRY_DOWNLOAD_TIMEOUT)
        .send()
        .await
        .map_err(|e| AgentError::Config(format!("ClawHub download request failed: {e}")))?;
    if resp.status().is_success() {
        let bytes = read_bounded_registry_bytes(
            resp,
            REGISTRY_ARCHIVE_MAX_BYTES,
            "Invalid ClawHub download payload",
        )
        .await?;
        return extract_clawhub_archive(&bytes).map(Some);
    }
    if resp.status() == reqwest::StatusCode::TOO_MANY_REQUESTS {
        return Ok(None);
    }
    let status = resp.status();
    let body = read_bounded_http_error_body(resp, REGISTRY_ERROR_BODY_MAX_BYTES).await;
    Err(AgentError::Config(format!(
        "ClawHub download failed for '{slug}@{version}' ({status}): {body}"
    )))
}

fn matches_marketplace_skill(
    req: &str,
    plugin_name: &str,
    normalized_lower: &str,
    basename: &str,
) -> bool {
    req == basename
        || req == normalized_lower
        || req == format!("{plugin_name}/{basename}")
        || req == format!("{plugin_name}/{normalized_lower}")
}

fn format_marketplace_suggestions(mut candidates: Vec<String>) -> String {
    candidates.sort();
    candidates.dedup();
    if candidates.is_empty() {
        "none".to_string()
    } else {
        candidates
            .into_iter()
            .take(8)
            .collect::<Vec<_>>()
            .join(", ")
    }
}

fn select_claude_marketplace_skill(
    manifest: ClaudeMarketplaceManifest,
    requested: &str,
) -> Result<ResolvedSkillSource, AgentError> {
    let req = requested.trim().trim_matches('/').to_ascii_lowercase();
    let mut candidate_paths = Vec::new();
    for plugin in manifest.plugins {
        let plugin_name = plugin.name.to_ascii_lowercase();
        for skill_path in plugin.skills {
            let normalized = skill_path
                .trim()
                .trim_start_matches("./")
                .trim_start_matches('/')
                .to_string();
            if normalized.is_empty() {
                continue;
            }
            let normalized_lower = normalized.to_ascii_lowercase();
            let basename = normalized_lower
                .split('/')
                .next_back()
                .unwrap_or(normalized_lower.as_str());
            if matches_marketplace_skill(&req, &plugin_name, &normalized_lower, basename) {
                return Ok(ResolvedSkillSource {
                    repo: "anthropics/skills".to_string(),
                    branch: "main".to_string(),
                    skill_dir: normalized,
                });
            }
            if basename.contains(&req) || normalized_lower.contains(&req) {
                candidate_paths.push(normalized);
            }
        }
    }
    let suggestions = format_marketplace_suggestions(candidate_paths);
    Err(AgentError::Config(format!(
        "Claude marketplace skill '{requested}' not found. Suggestions: {suggestions}"
    )))
}
