// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

async fn resolve_lock_entry_source(
    client: &reqwest::Client,
    entry: &SkillHubInstalledEntry,
    taps: &[String],
) -> Result<RegistryInstallSource, AgentError> {
    resolve_lock_entry_source_with_bases(
        client,
        entry,
        taps,
        GITHUB_API_BASE,
        HERMES_SKILLS_INDEX_URL,
    )
    .await
}

async fn resolve_lock_entry_source_with_bases(
    client: &reqwest::Client,
    entry: &SkillHubInstalledEntry,
    taps: &[String],
    github_api_base: &str,
    registry_index_url: &str,
) -> Result<RegistryInstallSource, AgentError> {
    match entry.source.as_str() {
        "official" => resolve_official_skill_source(client, &entry.identifier)
            .await
            .map(RegistryInstallSource::GitRepo),
        "lobehub" => Ok(RegistryInstallSource::LobeRegistry {
            slug: entry.identifier.clone(),
        }),
        "claude-marketplace" => resolve_claude_marketplace_skill(client, &entry.identifier)
            .await
            .map(RegistryInstallSource::GitRepo),
        "tap" => {
            let resolved =
                if let Some((repo, skill_dir)) = parse_repo_skill_identifier(&entry.identifier) {
                    let branch =
                        github_default_branch_with_base(client, github_api_base, &repo).await?;
                    ResolvedSkillSource {
                        repo,
                        branch,
                        skill_dir,
                    }
                } else {
                    resolve_skill_via_taps(client, taps, &entry.name).await?
                };
            Ok(RegistryInstallSource::GitRepo(resolved))
        }
        "github" => {
            let resolved = if let Some((repo, maybe_branch, skill_dir)) =
                parse_explicit_github_skill(&entry.identifier)
            {
                let branch = match maybe_branch {
                    Some(branch) => branch,
                    None => github_default_branch(client, &repo).await?,
                };
                ResolvedSkillSource {
                    repo,
                    branch,
                    skill_dir,
                }
            } else {
                resolve_skill_in_repo(client, &entry.identifier, &entry.name, None).await?
            };
            Ok(RegistryInstallSource::GitRepo(resolved))
        }
        other => {
            match resolve_registry_index(
                client.get(registry_index_url),
                &entry.identifier,
                Some(other),
            )
            .await
            {
                Ok(hit) => match hit.install_source {
                    RegistryInstallSource::GitRepo(source) => {
                        let branch =
                            github_default_branch_with_base(client, github_api_base, &source.repo)
                                .await?;
                        Ok(RegistryInstallSource::GitRepo(ResolvedSkillSource {
                            branch,
                            ..source
                        }))
                    }
                    other_source => Ok(other_source),
                },
                Err(_) => Err(AgentError::Config(format!(
                    "Unknown hub source '{}' for installed skill '{}'",
                    entry.source, entry.name
                ))),
            }
        }
    }
}

async fn fetch_registry_install_source(
    client: &reqwest::Client,
    source: RegistryInstallSource,
) -> Result<Vec<(String, Bytes)>, AgentError> {
    match source {
        RegistryInstallSource::GitRepo(resolved) => {
            fetch_skill_files_from_github(client, &resolved).await
        }
        RegistryInstallSource::LobeRegistry { slug } => {
            fetch_lobehub_skill_files(client, LOBEHUB_AGENTS_BASE, &slug).await
        }
    }
}

async fn fetch_bundle_for_lock_entry(
    client: &reqwest::Client,
    entry: &SkillHubInstalledEntry,
    taps: &[String],
) -> Result<Vec<(String, Bytes)>, AgentError> {
    let source = resolve_lock_entry_source(client, entry, taps).await?;
    fetch_registry_install_source(client, source).await
}

/// Whether the skill folder `dir` holds anything but the copy recorded as `recorded_hash`, with the
/// files `listed`, when it was installed. Files that tools generated later do not count.
///
/// A link always counts, because an install writes only plain files and folders. A folder that
/// cannot be read counts as well, so its files are kept.
fn skill_has_local_edits(dir: &Path, recorded_hash: &str, listed: &[String]) -> bool {
    if dir.is_symlink() {
        return true;
    }
    if !dir.exists() {
        return false;
    }
    let mut files = Vec::new();
    let mut others = Vec::new();
    let read = collect_skill_files_recursive(dir, dir, &mut files, &mut others);
    if read.is_err() || !others.is_empty() {
        return true;
    }
    files.sort_by(|a, b| a.0.cmp(&b.0));
    let unedited = |files: &[(String, Vec<u8>)]| match recorded_hash.strip_prefix("md5:") {
        // The bundled skill sync records this hash, and no file names, for the official skills.
        // It never covers a `.DS_Store` file.
        Some(md5) => {
            let hashed = files
                .iter()
                .filter(|(name, _)| !name.split('/').any(|part| part.starts_with(".DS_Store")));
            hermes_skills::files_hash(hashed.map(|file| (&file.0, &file.1))) == md5
        }
        None => hash_skill_bundle(files) == recorded_hash,
    };
    if unedited(&files) {
        return false;
    }
    files.retain(|(name, _)| !is_generated_skill_file(name, listed));
    !unedited(&files)
}

/// Installs a skill, but never over one the user wrote or edited.
fn install_skill_files(
    skills_dir: &std::path::Path,
    install_name: &str,
    files: &[(String, Bytes)],
) -> Result<std::path::PathBuf, AgentError> {
    let target = skills_dir.join(install_name);
    let (recorded_hash, listed) = read_skills_hub_lock(skills_dir)?
        .installed
        .into_iter()
        .find(|entry| entry.install_path == install_name)
        .map(|entry| (entry.content_hash, entry.files))
        .unwrap_or_default();
    if skill_has_local_edits(&target, &recorded_hash, &listed) {
        return Err(AgentError::Config(format!(
            "{} holds a skill that you wrote or edited, so it was not replaced. To replace it, move or delete that folder first.",
            target.display()
        )));
    }
    replace_skill_files(skills_dir, install_name, files)
}

/// Installs a skill over whatever its folder holds.
fn replace_skill_files(
    skills_dir: &std::path::Path,
    install_name: &str,
    files: &[(String, Bytes)],
) -> Result<std::path::PathBuf, AgentError> {
    skill_guard_scan_bundle(files)?;

    std::fs::create_dir_all(skills_dir)
        .map_err(|e| AgentError::Io(format!("Failed to create skills dir: {}", e)))?;

    // Write the bundle into a hidden staging folder (skill loaders skip
    // dot folders) and replace the installed skill only once it is complete,
    // so a refused bundle leaves the installed skill in place.
    let staging = tempfile::Builder::new()
        .prefix(".install-")
        .tempdir_in(skills_dir)
        .map_err(|e| AgentError::Io(format!("Failed to create skill dir: {}", e)))?;

    for (rel_path, bytes) in files {
        ensure_safe_relative_path(rel_path)?;
        let output = staging.path().join(rel_path);
        let parent = output.parent().unwrap_or(std::path::Path::new("."));
        std::fs::create_dir_all(parent)
            .map_err(|e| AgentError::Io(format!("Failed to create parent dirs: {}", e)))?;
        std::fs::write(&output, bytes)
            .map_err(|e| AgentError::Io(format!("Failed to write {}: {}", output.display(), e)))?;
    }

    let target = skills_dir.join(install_name);
    if !staging.path().join("SKILL.md").is_file() {
        return Err(AgentError::Config(format!(
            "Skill bundle has no SKILL.md file; {} is unchanged",
            target.display()
        )));
    }

    let backup = staging.path().with_extension("old");
    if let Some(warning) = swap_skill_dir(staging.path(), &target, &backup, |from, to| {
        std::fs::rename(from, to)
    })? {
        eprintln!("{warning}");
    }
    Ok(target)
}

/// Move the installed skill at `target` aside to `backup`, move `staging` into
/// its place, and put the old skill back if the new one cannot take its place.
/// `rename` is `std::fs::rename` outside tests. Returns a warning naming
/// `backup` when the old skill cannot be removed afterwards.
fn swap_skill_dir(
    staging: &std::path::Path,
    target: &std::path::Path,
    backup: &std::path::Path,
    rename: impl Fn(&std::path::Path, &std::path::Path) -> std::io::Result<()>,
) -> Result<Option<String>, AgentError> {
    // A link whose target is gone does not exist, but it still has the name.
    let moved_aside = target.exists() || target.is_symlink();
    if moved_aside {
        rename(target, backup)
            .map_err(|e| AgentError::Io(format!("Failed to remove existing skill dir: {}", e)))?;
    }
    if let Err(e) = rename(staging, target) {
        return Err(AgentError::Io(match moved_aside.then(|| rename(backup, target)) {
            Some(Err(restore)) => format!(
                "Failed to create skill dir: {e}; the previous skill could not be restored ({restore}) and is kept at {}",
                backup.display()
            ),
            _ => format!("Failed to create skill dir: {}", e),
        }));
    }
    Ok(moved_aside
        .then(|| remove_skill_folder(backup))
        .and_then(Result::err)
        .map(|e| {
            format!(
                "Warning: the previous copy of the skill could not be removed ({e}) and is left at {}",
                backup.display()
            )
        }))
}

/// Deletes the skill folder `path`. If it is a link, only the link goes, never its target.
fn remove_skill_folder(path: &Path) -> std::io::Result<()> {
    if path.is_symlink() {
        // Windows removes a link to a folder as a folder. Elsewhere every link is a file.
        return std::fs::remove_dir(path).or_else(|_| std::fs::remove_file(path));
    }
    std::fs::remove_dir_all(path)
}

fn skill_auto_bootstrap_enabled() -> bool {
    !std::env::var("HERMES_SKILL_AUTO_BOOTSTRAP")
        .ok()
        .is_some_and(|value| {
            matches!(
                value.trim().to_ascii_lowercase().as_str(),
                "0" | "false" | "no" | "off"
            )
        })
}

fn skill_bootstrap_force_confirmed() -> bool {
    std::env::var("HERMES_SKILL_BOOTSTRAP_ASSUME_YES")
        .ok()
        .is_some_and(|value| {
            matches!(
                value.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "yes" | "on"
            )
        })
        || std::env::var("HERMES_SKILL_BOOTSTRAP_FORCE")
            .ok()
            .is_some_and(|value| {
                matches!(
                    value.trim().to_ascii_lowercase().as_str(),
                    "1" | "true" | "yes" | "on"
                )
            })
}

fn prompt_bootstrap_yes_no(prompt: &str, default_yes: bool) -> bool {
    let stdin = std::io::stdin();
    if !can_ask(&stdin, &std::io::stdout()) {
        println!("There is no terminal to confirm these commands on. Set HERMES_SKILL_BOOTSTRAP_ASSUME_YES=1 to allow them.");
        return false;
    }
    prompt_bootstrap_yes_no_from(&mut stdin.lock(), prompt, default_yes)
}

fn prompt_bootstrap_yes_no_from(
    reader: &mut impl std::io::BufRead,
    prompt: &str,
    default_yes: bool,
) -> bool {
    use std::io::Write as _;
    print!("{}", prompt);
    let _ = std::io::stdout().flush();
    let mut buf = String::new();
    match reader.read_line(&mut buf) {
        // The input has ended or failed, so nobody answered: do not take that as consent.
        Ok(0) | Err(_) => return false,
        Ok(_) => {}
    }
    let answer = buf.trim().to_ascii_lowercase();
    if answer.is_empty() {
        return default_yes;
    }
    matches!(answer.as_str(), "y" | "yes")
}

fn push_bootstrap_command_if_present(commands: &mut Vec<String>, raw: Option<&str>) {
    if let Some(raw) = raw {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            commands.push(trimmed.to_string());
        }
    }
}

fn collect_bootstrap_commands_from_value(value: &serde_json::Value, out: &mut Vec<String>) {
    match value {
        serde_json::Value::String(s) => push_bootstrap_command_if_present(out, Some(s)),
        serde_json::Value::Array(arr) => {
            for item in arr {
                if let Some(s) = item.as_str() {
                    push_bootstrap_command_if_present(out, Some(s));
                }
            }
        }
        serde_json::Value::Object(map) => {
            push_bootstrap_command_if_present(out, map.get("command").and_then(|v| v.as_str()));
            if let Some(commands) = map.get("commands") {
                collect_bootstrap_commands_from_value(commands, out);
            }
            if let Some(script) = map.get("script").and_then(|v| v.as_str()) {
                let script = script.trim();
                if !script.is_empty() {
                    if script.ends_with(".py") {
                        out.push(format!("python3 {}", script));
                    } else {
                        out.push(format!("bash {}", script));
                    }
                }
            }
            if let Some(scripts) = map.get("scripts").and_then(|v| v.as_array()) {
                for script in scripts {
                    if let Some(script) = script.as_str() {
                        let script = script.trim();
                        if script.is_empty() {
                            continue;
                        }
                        if script.ends_with(".py") {
                            out.push(format!("python3 {}", script));
                        } else {
                            out.push(format!("bash {}", script));
                        }
                    }
                }
            }
        }
        _ => {}
    }
}

fn parse_skill_bootstrap_plan(
    files: &[(String, Bytes)],
) -> Result<Option<SkillBootstrapPlan>, AgentError> {
    let skill_md = files
        .iter()
        .find_map(|(path, bytes)| {
            if path == "SKILL.md" {
                Some(bytes)
            } else {
                None
            }
        })
        .ok_or_else(|| AgentError::Config("Installed skill payload is missing SKILL.md".into()))?;

    let content = std::str::from_utf8(skill_md)
        .map_err(|e| AgentError::Config(format!("Installed SKILL.md is not valid UTF-8: {}", e)))?;
    let (frontmatter, _body) = hermes_tools::tools::skill_utils::parse_frontmatter(content);

    let mut commands = Vec::new();
    for key in [
        "bootstrap",
        "setup",
        "install",
        "bootstrap_command",
        "setup_command",
        "install_command",
        "bootstrap_commands",
        "setup_commands",
        "install_commands",
    ] {
        if let Some(value) = frontmatter.get(key) {
            collect_bootstrap_commands_from_value(value, &mut commands);
        }
    }

    let mut dedup = HashSet::new();
    let normalized: Vec<String> = commands
        .into_iter()
        .filter_map(|cmd| {
            let trimmed = cmd.trim().to_string();
            if trimmed.is_empty() || !dedup.insert(trimmed.clone()) {
                None
            } else {
                Some(trimmed)
            }
        })
        .collect();

    if normalized.is_empty() {
        Ok(None)
    } else {
        Ok(Some(SkillBootstrapPlan {
            commands: normalized,
        }))
    }
}

fn is_allowed_bootstrap_executable(executable: &str) -> bool {
    let normalized = executable
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(executable)
        .trim()
        .to_ascii_lowercase();
    SKILL_BOOTSTRAP_ALLOWED_EXECUTABLES
        .iter()
        .any(|allowed| *allowed == normalized)
}

fn parse_bootstrap_command(raw: &str) -> Result<ParsedBootstrapCommand, AgentError> {
    parse_guarded_bootstrap_command(raw)
}

async fn execute_bootstrap_command(
    skill_dir: &Path,
    command: &ParsedBootstrapCommand,
) -> Result<(), AgentError> {
    execute_bootstrap_command_with_limits(
        skill_dir,
        command,
        bootstrap_command_timeout(),
        BOOTSTRAP_OUTPUT_MAX_BYTES,
    )
    .await
}

fn format_bootstrap_text(text: &str) -> String {
    text.chars()
        .map(|c| {
            let hidden = matches!(
                c,
                '\u{061c}'
                    | '\u{200b}'..='\u{200f}'
                    | '\u{2028}'..='\u{202e}'
                    | '\u{2060}'
                    | '\u{2066}'..='\u{2069}'
                    | '\u{feff}'
            );
            if c.is_control() || hidden || c == '\\' {
                c.escape_default().to_string()
            } else {
                c.to_string()
            }
        })
        .collect()
}

fn is_denied_bootstrap_command(parsed: &ParsedBootstrapCommand) -> bool {
    let resolved = std::iter::once(parsed.executable.as_str())
        .chain(parsed.args.iter().map(String::as_str))
        .collect::<Vec<_>>()
        .join(" ");
    matches!(
        hermes_tools::check_approval(&parsed.display),
        hermes_tools::ApprovalDecision::Denied
    ) || matches!(
        hermes_tools::check_approval(&resolved),
        hermes_tools::ApprovalDecision::Denied
    )
}

async fn maybe_run_skill_bootstrap(
    install_name: &str,
    skill_dir: &Path,
    files: &[(String, Bytes)],
) -> Result<(), AgentError> {
    if !skill_auto_bootstrap_enabled() {
        println!("Skill bootstrap skipped: HERMES_SKILL_AUTO_BOOTSTRAP=0.");
        return Ok(());
    }

    let Some(plan) = parse_skill_bootstrap_plan(files)? else {
        return Ok(());
    };

    let mut runnable: Vec<ParsedBootstrapCommand> = Vec::new();
    let mut blocked: Vec<(String, String)> = Vec::new();
    for raw in plan.commands {
        match parse_bootstrap_command(&raw) {
            Ok(parsed) => {
                if is_denied_bootstrap_command(&parsed) {
                    blocked.push((
                        parsed.display,
                        "blocked by command approval policy".to_string(),
                    ));
                } else {
                    runnable.push(parsed);
                }
            }
            Err(err) => blocked.push((raw, err.to_string())),
        }
    }

    println!(
        "Detected bootstrap plan for '{}': {} runnable command(s), {} blocked.",
        format_bootstrap_text(install_name),
        runnable.len(),
        blocked.len()
    );
    for (cmd, reason) in &blocked {
        println!(
            "  - blocked: `{}` ({})",
            format_bootstrap_text(cmd),
            format_bootstrap_text(reason)
        );
    }
    if runnable.is_empty() {
        return Ok(());
    }
    for command in &runnable {
        println!("  - run: {}", format_bootstrap_text(&command.display));
    }

    let force_yes = skill_bootstrap_force_confirmed();
    if !force_yes {
        let proceed = prompt_bootstrap_yes_no("Run these bootstrap commands now? [y/N]: ", false);
        if !proceed {
            println!("Skipped bootstrap execution.");
            return Ok(());
        }
    }

    let label = if force_yes { "forced" } else { "confirmed" };
    for command in runnable {
        println!(
            "  • running ({label}): {}",
            format_bootstrap_text(&command.display)
        );
        execute_bootstrap_command(skill_dir, &command).await?;
    }

    Ok(())
}

#[cfg(all(test, any(coverage, feature = "coverage-gen")))]
#[path = "install_bootstrap_coverage_gen.rs"]
mod coverage_gen_commands_command_catalog_skill_resolution_install_bootstrap;
