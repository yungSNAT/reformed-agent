fn skill_directories<'a>(
    tree: &'a [GitHubTreeEntry],
    path_prefix: &'a str,
) -> impl Iterator<Item = (&'a str, &'a str)> {
    tree.iter().filter_map(move |entry| {
        if entry.kind != "blob"
            || !entry.path.starts_with(path_prefix)
            || !entry.path.ends_with("/SKILL.md")
        {
            return None;
        }
        let directory = entry.path.trim_end_matches("/SKILL.md");
        let name = directory.split('/').next_back().unwrap_or(directory);
        Some((directory, name))
    })
}

trait SkillTapSource {
    fn branch_and_tree(
        &self,
        repo: &str,
    ) -> impl std::future::Future<Output = Result<(String, Vec<GitHubTreeEntry>), AgentError>> + Send;
}

async fn branch_and_tree_with_base(
    client: &reqwest::Client,
    api_base: &str,
    repo: &str,
) -> Result<(String, Vec<GitHubTreeEntry>), AgentError> {
    let branch = github_default_branch_with_base(client, api_base, repo).await?;
    let tree = github_repo_tree_with_base(client, api_base, repo, &branch).await?;
    Ok((branch, tree))
}

impl SkillTapSource for reqwest::Client {
    async fn branch_and_tree(
        &self,
        repo: &str,
    ) -> Result<(String, Vec<GitHubTreeEntry>), AgentError> {
        branch_and_tree_with_base(self, GITHUB_API_BASE, repo).await
    }
}

async fn resolve_skill_via_taps(
    source: &impl SkillTapSource,
    taps: &[String],
    requested_skill: &str,
) -> Result<ResolvedSkillSource, AgentError> {
    let mut suggestions: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    for tap in taps {
        let Some(spec) = parse_skill_tap_spec(tap) else {
            continue;
        };
        let Ok((branch, tree)) = source.branch_and_tree(&spec.repo).await else {
            continue;
        };
        let path_prefix = if spec.path.is_empty() {
            String::new()
        } else {
            format!("{}/", spec.path.trim_matches('/'))
        };
        for (skill_dir, skill_name) in skill_directories(&tree, &path_prefix) {
            if skill_name.eq_ignore_ascii_case(requested_skill) {
                return Ok(ResolvedSkillSource {
                    repo: spec.repo.clone(),
                    branch,
                    skill_dir: skill_dir.to_string(),
                });
            }
            if skill_name
                .to_ascii_lowercase()
                .contains(&requested_skill.to_ascii_lowercase())
            {
                suggestions.insert(skill_name.to_string());
            }
        }
    }

    let suggestion_text = if suggestions.is_empty() {
        "none".to_string()
    } else {
        suggestions
            .into_iter()
            .take(8)
            .collect::<Vec<_>>()
            .join(", ")
    };
    Err(AgentError::Config(format!(
        "Skill '{}' not found in configured taps. Suggestions: {}",
        requested_skill, suggestion_text
    )))
}

async fn resolve_skill_in_repo(
    source: &impl SkillTapSource,
    repo: &str,
    requested_skill: &str,
    preferred_prefix: Option<&str>,
) -> Result<ResolvedSkillSource, AgentError> {
    let (branch, tree) = source.branch_and_tree(repo).await?;
    let skill_dir = select_repository_skill(&tree, repo, requested_skill, preferred_prefix)?;

    Ok(ResolvedSkillSource {
        repo: repo.to_string(),
        branch,
        skill_dir,
    })
}

fn select_repository_skill(
    tree: &[GitHubTreeEntry],
    repo: &str,
    requested_skill: &str,
    preferred_prefix: Option<&str>,
) -> Result<String, AgentError> {
    let preferred_prefix = preferred_prefix
        .map(|v| v.trim_matches('/').to_string())
        .unwrap_or_default();
    let mut exact_candidates: Vec<String> = Vec::new();
    let mut fuzzy_candidates: std::collections::BTreeSet<String> =
        std::collections::BTreeSet::new();

    for (skill_dir, skill_name) in skill_directories(tree, "") {
        if skill_name.eq_ignore_ascii_case(requested_skill) {
            exact_candidates.push(skill_dir.to_string());
        } else if skill_name
            .to_ascii_lowercase()
            .contains(&requested_skill.to_ascii_lowercase())
        {
            fuzzy_candidates.insert(skill_name.to_string());
        }
    }

    if exact_candidates.is_empty() {
        let suggestion_text = if fuzzy_candidates.is_empty() {
            "none".to_string()
        } else {
            fuzzy_candidates
                .into_iter()
                .take(8)
                .collect::<Vec<_>>()
                .join(", ")
        };
        return Err(AgentError::Config(format!(
            "Skill '{}' not found in repo {}. Suggestions: {}",
            requested_skill, repo, suggestion_text
        )));
    }

    exact_candidates.sort_by_key(|candidate| {
        let preferred = if preferred_prefix.is_empty() {
            1usize
        } else if candidate.starts_with(&format!("{}/", preferred_prefix)) {
            0usize
        } else {
            1usize
        };
        (preferred, candidate.len(), candidate.clone())
    });
    exact_candidates
        .into_iter()
        .next()
        .ok_or_else(|| AgentError::Config("No matching skill path found.".into()))
}

async fn search_skills_via_taps(
    source: &impl SkillTapSource,
    taps: &[String],
    query: &str,
    limit: usize,
) -> Result<Vec<(String, String)>, AgentError> {
    let query_l = query.to_ascii_lowercase();
    let mut seen: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    let mut out: Vec<(String, String)> = Vec::new();

    for tap in taps {
        let Some(spec) = parse_skill_tap_spec(tap) else {
            continue;
        };
        let Ok((_, tree)) = source.branch_and_tree(&spec.repo).await else {
            continue;
        };
        let path_prefix = if spec.path.is_empty() {
            String::new()
        } else {
            format!("{}/", spec.path.trim_matches('/'))
        };
        for (skill_dir, skill_name) in skill_directories(&tree, &path_prefix) {
            if !skill_name.to_ascii_lowercase().contains(&query_l) {
                continue;
            }
            let key = format!("{}/{}", spec.repo, skill_dir);
            if seen.insert(key.clone()) {
                out.push((skill_name.to_string(), key));
                if out.len() >= limit {
                    return Ok(out);
                }
            }
        }
    }

    Ok(out)
}

async fn fetch_skill_files_from_github(
    client: &reqwest::Client,
    source: &ResolvedSkillSource,
) -> Result<Vec<(String, Bytes)>, AgentError> {
    fetch_github_skill_entries(
        client,
        source,
        github_repo_tree(client, &source.repo, &source.branch),
        "https://raw.githubusercontent.com",
        GITHUB_API_BASE,
        github_request,
    )
    .await
}

async fn fetch_github_skill_entries(
    client: &reqwest::Client,
    source: &ResolvedSkillSource,
    tree: impl std::future::Future<Output = Result<Vec<GitHubTreeEntry>, AgentError>>,
    raw_base: &str,
    api_base: &str,
    api_request: fn(&reqwest::Client, &str, &str) -> reqwest::RequestBuilder,
) -> Result<Vec<(String, Bytes)>, AgentError> {
    let tree = tree.await?;
    let prefix = format!("{}/", source.skill_dir.trim_matches('/'));
    let mut files = Vec::new();

    for entry in tree {
        if entry.kind != "blob" || !entry.path.starts_with(&prefix) {
            continue;
        }
        let rel_path = entry.path[prefix.len()..].to_string();
        ensure_safe_relative_path(&rel_path)?;
        let encoded_path = entry
            .path
            .split('/')
            .map(urlencoding::encode)
            .collect::<Vec<_>>()
            .join("/");
        let raw_url = format!(
            "{raw_base}/{}/{}/{encoded_path}",
            source.repo, source.branch
        );
        let bytes = match client
            .get(&raw_url)
            .header("User-Agent", "reformed-agent")
            .timeout(std::time::Duration::from_secs(25))
            .send()
            .await
        {
            Ok(resp) if resp.status().is_success() => resp
                .bytes()
                .await
                .map_err(|e| AgentError::Config(format!("Invalid file payload: {}", e)))?,
            _ => {
                let api_url = format!(
                    "{api_base}/repos/{}/contents/{encoded_path}?ref={}",
                    source.repo,
                    urlencoding::encode(&source.branch)
                );
                let resp = api_request(client, &api_url, "application/vnd.github.v3.raw")
                    .timeout(std::time::Duration::from_secs(25))
                    .send()
                    .await
                    .map_err(|e| {
                        AgentError::Config(format!("GitHub file download failed: {}", e))
                    })?;
                if !resp.status().is_success() {
                    let status = resp.status();
                    let body = resp.text().await.unwrap_or_default();
                    return Err(AgentError::Config(format!(
                        "Failed to download {} from {} ({}): {}",
                        rel_path, source.repo, status, body
                    )));
                }
                resp.bytes()
                    .await
                    .map_err(|e| AgentError::Config(format!("Invalid file payload: {}", e)))?
            }
        };
        files.push((rel_path, bytes));
    }

    if !files.iter().any(|(path, _)| path == "SKILL.md") {
        return Err(AgentError::Config(format!(
            "Resolved source {}/{} is missing SKILL.md",
            source.repo, source.skill_dir
        )));
    }
    Ok(files)
}

async fn fetch_lobehub_skill_files(
    client: &reqwest::Client,
    registry: &str,
    slug: &str,
) -> Result<Vec<(String, Bytes)>, AgentError> {
    let url = format!("{registry}/{slug}.json");
    let resp = client
        .get(&url)
        .header("Accept", "application/json,text/plain,*/*")
        .header("User-Agent", "Mozilla/5.0 reformed-agent")
        .timeout(std::time::Duration::from_secs(25))
        .send()
        .await
        .map_err(|e| AgentError::Config(format!("LobeHub request failed: {}", e)))?;
    if !resp.status().is_success() {
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        return Err(AgentError::Config(format!(
            "LobeHub lookup failed for '{}' ({}): {}",
            slug, status, body
        )));
    }
    let payload = resp
        .json::<LobeHubAgentResponse>()
        .await
        .map_err(|e| AgentError::Config(format!("Invalid LobeHub payload: {}", e)))?;
    let md = build_lobehub_skill_markdown(&payload, slug);
    Ok(vec![("SKILL.md".to_string(), Bytes::from(md))])
}

#[cfg(all(test, any(coverage, feature = "coverage-gen")))]
#[path = "tap_resolution_coverage_gen.rs"]
mod coverage_gen_commands_command_catalog_skill_resolution_tap_resolution;
