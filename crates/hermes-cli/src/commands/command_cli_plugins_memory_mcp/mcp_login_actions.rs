struct PreparedMcpLogin {
    entry: crate::mcp_config::McpServerEntry,
    server_url: Option<String>,
    ambiguous_env_key: bool,
    generation: u64,
}

/// One rotatable `${VAR}` secret field shown during static-secret MCP rotation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SecretRotationField {
    pub name: String,
    pub required: bool,
    pub secret: bool,
    pub prompt: String,
}

/// Ordered secret-rotation plan for a non-OAuth MCP server referencing `${VAR}` keys.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SecretRotationPlan {
    pub server_name: String,
    pub fields: Vec<SecretRotationField>,
}

/// Refuses OAuth authorisation for stdio servers and header/API-key servers.
pub(crate) fn guard_oauth_authorize_entry(
    entry: &crate::mcp_config::McpServerEntry,
) -> Result<(), hermes_core::AgentError> {
    let shown = crate::mcp_config::redact_display(&entry.name);
    if entry.url.is_none() {
        return Err(hermes_core::AgentError::Config(format!(
            "'{shown}' is a stdio server: it takes env keys, not OAuth"
        )));
    }
    if entry.uses_header_auth() {
        return Err(hermes_core::AgentError::Config(format!(
            "'{shown}' uses header/API-key auth, not OAuth"
        )));
    }
    Ok(())
}

/// Builds a secret-rotation plan for a non-OAuth MCP entry referencing `${VAR}` keys.
///
/// Single-key rotation always marks the field required (never blank). Multi-key rotation
/// permits leaving an already-saved `.env` key blank to keep its existing value.
pub(crate) fn build_secret_rotation_plan(
    entry: &crate::mcp_config::McpServerEntry,
    saved_env: &std::collections::BTreeMap<String, String>,
) -> Option<SecretRotationPlan> {
    if entry.uses_oauth() {
        return None;
    }
    let keys = entry.rotatable_env_refs();
    if keys.is_empty() {
        return None;
    }
    let always_required = keys.len() == 1;
    let fields = keys
        .into_iter()
        .map(|key| {
            let has_saved = saved_env
                .get(&key)
                .is_some_and(|val| !val.trim().is_empty());
            let required = always_required || !has_saved;
            let prompt = if !always_required && has_saved {
                format!("{key} (saved in .env; leave blank to keep)")
            } else {
                format!("Enter {key}")
            };
            SecretRotationField {
                name: key,
                required,
                secret: true,
                prompt,
            }
        })
        .collect();
    Some(SecretRotationPlan {
        server_name: entry.name.clone(),
        fields,
    })
}

/// Validates every non-empty submitted key before any `.env` write occurs, ensuring
/// denylisted or malformed keys fail atomically with zero partial writes.
pub(crate) fn validate_env_batch_writable(
    submitted: &std::collections::BTreeMap<String, String>,
) -> Result<std::collections::BTreeMap<String, String>, hermes_core::AgentError> {
    let mut cleaned = std::collections::BTreeMap::new();
    for (raw_key, raw_value) in submitted {
        let key = raw_key.trim();
        let value = raw_value.trim();
        if value.is_empty() {
            continue;
        }
        if value.contains('\n') || value.contains('\r') {
            return Err(hermes_core::AgentError::Config(format!(
                "Environment variable '{key}' value must not contain newline characters"
            )));
        }
        crate::mcp_config::validate_env_var_name_for_write(key)
            .map_err(hermes_core::AgentError::Config)?;
        cleaned.insert(key.to_string(), value.to_string());
    }
    Ok(cleaned)
}

fn parse_dotenv_line(line: &str) -> Option<(String, String)> {
    let trimmed = line.trim();
    if trimmed.is_empty() || trimmed.starts_with('#') {
        return None;
    }
    let body = trimmed
        .strip_prefix("export ")
        .map(str::trim_start)
        .unwrap_or(trimmed);
    let (raw_key, raw_val) = body.split_once('=')?;
    let key = raw_key.trim();
    if key.is_empty() {
        return None;
    }
    let val = raw_val.trim();
    let unquoted = if val.starts_with('"') && val.ends_with('"') && val.len() >= 2 {
        val[1..val.len() - 1]
            .replace("\\\"", "\"")
            .replace("\\\\", "\\")
    } else if val.starts_with('\'') && val.ends_with('\'') && val.len() >= 2 {
        val[1..val.len() - 1].to_string()
    } else {
        val.to_string()
    };
    Some((key.to_string(), unquoted))
}

fn load_dotenv_map(env_path: &Path) -> std::collections::BTreeMap<String, String> {
    let mut map = std::collections::BTreeMap::new();
    let Ok(raw) = std::fs::read_to_string(env_path) else {
        return map;
    };
    for line in raw.lines() {
        if let Some((key, val)) = parse_dotenv_line(line) {
            map.insert(key, val);
        }
    }
    map
}

fn format_dotenv_assignment(key: &str, value: &str) -> String {
    let needs_quotes = value.chars().any(|ch| {
        ch.is_whitespace() || matches!(ch, '#' | '"' | '\'' | '=' | '\\')
    });
    if needs_quotes {
        let escaped = value.replace('\\', "\\\\").replace('"', "\\\"");
        format!("{key}=\"{escaped}\"")
    } else {
        format!("{key}={value}")
    }
}

/// Atomically upserts validated rotated secret keys into `.env` with owner-only
/// permissions without touching `config.yaml` or `mcp_servers.json`.
pub(crate) fn commit_rotated_env_secrets(
    env_path: &Path,
    cleaned: &std::collections::BTreeMap<String, String>,
) -> Result<(), hermes_core::AgentError> {
    let existing = match std::fs::read_to_string(env_path) {
        Ok(content) => content,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(err) => return Err(hermes_core::AgentError::Io(err.to_string())),
    };
    let mut remaining = cleaned.clone();
    let mut lines: Vec<String> = Vec::new();
    for line in existing.lines() {
        if let Some((key, _)) = parse_dotenv_line(line) {
            if cleaned.contains_key(&key) {
                if let Some(new_val) = remaining.remove(&key) {
                    lines.push(format_dotenv_assignment(&key, &new_val));
                }
                continue;
            }
        }
        lines.push(line.to_string());
    }
    for (key, value) in remaining {
        lines.push(format_dotenv_assignment(&key, &value));
    }
    let mut rendered = lines.join("\n");
    if !rendered.is_empty() {
        rendered.push('\n');
    }
    hermes_config::atomic_write_owner_only(env_path, rendered.as_bytes())
        .map_err(|err| hermes_core::AgentError::Io(err.to_string()))
}

/// Validates submitted rotated secrets, probes the server with ephemeral merged
/// environment values before writing anything to disk, and commits `.env` only
/// when the probe succeeds.
pub(crate) async fn rotate_server_secrets_with_probe<F, Fut>(
    config_dir: &Path,
    entry: &crate::mcp_config::McpServerEntry,
    submitted: &std::collections::BTreeMap<String, String>,
    probe: F,
) -> Result<(), hermes_core::AgentError>
where
    F: FnOnce(std::collections::BTreeMap<String, String>) -> Fut,
    Fut: std::future::Future<Output = Result<(), hermes_core::AgentError>>,
{
    let env_path = config_dir.join(".env");
    let saved_env = load_dotenv_map(&env_path);
    let Some(plan) = build_secret_rotation_plan(entry, &saved_env) else {
        return Err(hermes_core::AgentError::Config(format!(
            "MCP server '{}' has no rotatable ${{VAR}} secret references",
            crate::mcp_config::redact_display(&entry.name)
        )));
    };
    let cleaned = validate_env_batch_writable(submitted)?;
    let allowed: std::collections::BTreeSet<&str> =
        plan.fields.iter().map(|field| field.name.as_str()).collect();
    for key in cleaned.keys() {
        if !allowed.contains(key.as_str()) {
            return Err(hermes_core::AgentError::Config(format!(
                "Environment variable '{key}' is not referenced by MCP server '{}'",
                crate::mcp_config::redact_display(&entry.name)
            )));
        }
    }
    for field in &plan.fields {
        if field.required && !cleaned.contains_key(&field.name) {
            return Err(hermes_core::AgentError::Config(format!(
                "Missing required secret '{}' for MCP server '{}'",
                field.name,
                crate::mcp_config::redact_display(&entry.name)
            )));
        }
    }
    let mut ephemeral_env = saved_env;
    for (key, value) in &cleaned {
        ephemeral_env.insert(key.clone(), value.clone());
    }
    probe(ephemeral_env).await?;

    let dir = config_dir.to_path_buf();
    let target_env = env_path;
    tokio::task::spawn_blocking(move || {
        mcp_auth::with_mcp_config_lock_in(&dir, |_| {
            commit_rotated_env_secrets(&target_env, &cleaned)
        })
    })
    .await
    .map_err(|err| hermes_core::AgentError::Io(format!("MCP secret commit task failed: {err}")))?
}

fn mcp_login_env_key(srv: &str) -> String {
    format!("MCP_{}_TOKEN", srv.to_uppercase().replace('-', "_"))
}

fn has_ambiguous_login_env_key(config: &crate::mcp_config::McpConfig, srv: &str) -> bool {
    let target_key = mcp_login_env_key(srv);
    config
        .servers
        .iter()
        .any(|entry| entry.name != srv && mcp_login_env_key(&entry.name) == target_key)
}

fn resolve_login_env_token(
    srv: &str,
    ambiguous_env_key: bool,
    lookup_env: impl FnOnce(&str) -> Option<String>,
) -> Result<Option<String>, hermes_core::AgentError> {
    let env_key = mcp_login_env_key(srv);
    let token = lookup_env(&env_key)
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty());
    if ambiguous_env_key && token.is_some() {
        return Err(hermes_core::AgentError::Config(format!(
            "environment variable '{}' is ambiguous across multiple configured MCP servers; \
             unset it to enter the token interactively for '{}'",
            crate::mcp_config::redact_display(&env_key),
            crate::mcp_config::redact_display(srv)
        )));
    }
    Ok(token)
}

fn read_mcp_login_token(
    srv: &str,
    ambiguous_env_key: bool,
) -> Result<String, hermes_core::AgentError> {
    if let Some(value) = resolve_login_env_token(srv, ambiguous_env_key, |key| {
        std::env::var(key).ok()
    })? {
        return Ok(value);
    }
    use std::io::{self, Write};
    print!("Token for '{}': ", crate::mcp_config::redact_display(srv));
    let _ = io::stdout().flush();
    let mut buf = String::new();
    io::stdin()
        .read_line(&mut buf)
        .map_err(|e| hermes_core::AgentError::Io(e.to_string()))?;
    Ok(buf.trim().to_string())
}

fn read_rotation_values_with<L, R>(
    plan: &SecretRotationPlan,
    mut lookup_env: L,
    mut read_line: R,
) -> Result<std::collections::BTreeMap<String, String>, hermes_core::AgentError>
where
    L: FnMut(&str) -> Option<String>,
    R: FnMut(&str) -> Result<String, hermes_core::AgentError>,
{
    let mut submitted = std::collections::BTreeMap::new();
    for field in &plan.fields {
        if let Some(val) = lookup_env(&field.name) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                submitted.insert(field.name.clone(), trimmed.to_string());
                continue;
            }
        }
        let raw = read_line(&field.prompt)?;
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            submitted.insert(field.name.clone(), trimmed.to_string());
        }
    }
    Ok(submitted)
}

fn read_rotation_values(
    plan: &SecretRotationPlan,
) -> Result<std::collections::BTreeMap<String, String>, hermes_core::AgentError> {
    use std::io::{self, Write};
    read_rotation_values_with(
        plan,
        |name| std::env::var(name).ok(),
        |prompt| {
            print!("{prompt}: ");
            let _ = io::stdout().flush();
            let mut buf = String::new();
            io::stdin()
                .read_line(&mut buf)
                .map_err(|err| hermes_core::AgentError::Io(err.to_string()))?;
            Ok(buf)
        },
    )
}

fn ensure_mcp_config_exists(mcp_config_path: &Path) -> Result<(), hermes_core::AgentError> {
    if !mcp_config_path.exists() {
        return Err(hermes_core::AgentError::Config(format!(
            "No MCP config found at {}",
            mcp_config_path.display()
        )));
    }
    Ok(())
}

fn resolve_login_server_entry(
    mcp_config_path: &Path,
    srv: &str,
) -> Result<(crate::mcp_config::McpServerEntry, bool), hermes_core::AgentError> {
    ensure_mcp_config_exists(mcp_config_path)?;
    let config = load_mcp_config(mcp_config_path)?;
    let Some(entry) = config.get(srv) else {
        return Err(hermes_core::AgentError::Config(format!(
            "MCP server '{}' is not configured",
            crate::mcp_config::redact_display(srv)
        )));
    };
    if let Some(ref url) = entry.url {
        mcp_auth::canonicalize_mcp_server_url(url)?;
    }
    let ambiguous_env_key = has_ambiguous_login_env_key(&config, srv);
    Ok((entry.clone(), ambiguous_env_key))
}

fn resolve_login_server_info(
    mcp_config_path: &Path,
    srv: &str,
) -> Result<(Option<String>, bool), hermes_core::AgentError> {
    resolve_login_server_entry(mcp_config_path, srv)
        .map(|(entry, ambiguous)| (entry.url, ambiguous))
}

fn resolve_login_server_url(
    mcp_config_path: &Path,
    srv: &str,
) -> Result<Option<String>, hermes_core::AgentError> {
    resolve_login_server_info(mcp_config_path, srv).map(|(url, _)| url)
}

fn resolve_login_canonical_url(
    mcp_config_path: &Path,
    srv: &str,
) -> Result<Option<mcp_auth::CanonicalMcpServerUrl>, hermes_core::AgentError> {
    let raw = resolve_login_server_url(mcp_config_path, srv)?;
    raw.as_deref()
        .map(mcp_auth::canonicalize_mcp_server_url)
        .transpose()
}

fn verify_login_target_unchanged(
    mcp_config_path: &Path,
    server_name: &str,
    expected_canonical: Option<&mcp_auth::CanonicalMcpServerUrl>,
    current_generation: u64,
    expected_generation: u64,
) -> Result<(), hermes_core::AgentError> {
    let current = resolve_login_canonical_url(mcp_config_path, server_name)?;
    if current.as_ref() != expected_canonical || current_generation != expected_generation {
        return Err(hermes_core::AgentError::Config(format!(
            "MCP server '{}' configuration changed during login; re-run `hermes mcp login`",
            crate::mcp_config::redact_display(server_name)
        )));
    }
    Ok(())
}

async fn prepare_mcp_login(
    config_dir: &Path,
    srv: &str,
) -> Result<PreparedMcpLogin, hermes_core::AgentError> {
    let dir = config_dir.to_path_buf();
    let server_name = srv.to_string();
    tokio::task::spawn_blocking(move || {
        let mcp_config_path = dir.join("mcp_servers.json");
        ensure_mcp_config_exists(&mcp_config_path)?;
        mcp_auth::with_mcp_config_lock_in(&dir, |config_lock| {
            let (entry, ambiguous_env_key) =
                resolve_login_server_entry(&mcp_config_path, &server_name)?;
            let server_url = entry.url.clone();
            let generation = config_lock.read_generation()?;
            Ok(PreparedMcpLogin {
                entry,
                server_url,
                ambiguous_env_key,
                generation,
            })
        })
    })
    .await
    .expect("MCP auth login prepare task did not panic")
}

async fn commit_mcp_login_token(
    config_dir: &Path,
    srv: &str,
    token: String,
    expected_url: Option<String>,
    expected_generation: u64,
) -> Result<(), hermes_core::AgentError> {
    let dir = config_dir.to_path_buf();
    let mcp_config_path = dir.join("mcp_servers.json");
    let mcp_auth_path = dir.join(mcp_auth::MCP_AUTH_FILENAME);
    let expected_canonical = expected_url
        .as_deref()
        .map(mcp_auth::canonicalize_mcp_server_url)
        .transpose()?;
    let server_name = srv.to_string();
    let server_name_check = server_name.clone();
    tokio::task::spawn_blocking(move || {
        mcp_auth::with_mcp_config_lock_in(&dir, |config_lock| {
            let current_generation = config_lock.read_generation()?;
            mcp_auth::store_mcp_auth_token_verified_in(
                &dir,
                &mcp_auth_path,
                &server_name,
                &token,
                expected_url.as_deref(),
                || {
                    verify_login_target_unchanged(
                        &mcp_config_path,
                        &server_name_check,
                        expected_canonical.as_ref(),
                        current_generation,
                        expected_generation,
                    )
                },
            )?;
            Ok(())
        })
    })
    .await
    .expect("MCP auth login commit task did not panic")
}

async fn probe_rotated_http_entry(
    config_dir: &Path,
    entry: &crate::mcp_config::McpServerEntry,
    ephemeral_env: &std::collections::BTreeMap<String, String>,
) -> Result<(), hermes_core::AgentError> {
    let Some(raw_url) = entry.url.as_deref() else {
        return Ok(());
    };
    if !entry.enabled {
        return Err(hermes_core::AgentError::Config(format!(
            "Cannot verify rotated secrets for disabled MCP server '{}'; enable it first",
            crate::mcp_config::redact_display(&entry.name)
        )));
    }
    let lookup = |key: &str| {
        ephemeral_env
            .get(key)
            .cloned()
            .or_else(|| std::env::var(key).ok())
    };
    let (expanded_url, url_unresolved) = crate::mcp_config::expand_env_template(raw_url, lookup);
    if url_unresolved {
        return Err(hermes_core::AgentError::Config(format!(
            "Cannot verify rotated secrets for '{}': server URL has unresolved env references",
            crate::mcp_config::redact_display(&entry.name)
        )));
    }
    let target = mcp_auth::validate_mcp_probe_url(&expanded_url)?;
    if !target.allows_bearer_auth {
        return Err(hermes_core::AgentError::Config(format!(
            "Cannot verify rotated secrets for '{}' over plaintext non-loopback http://; \
             use https:// or loopback http://",
            crate::mcp_config::redact_display(&entry.name)
        )));
    }
    for (raw_name, raw_value) in &entry.headers {
        let (expanded, has_unresolved) = crate::mcp_config::expand_env_template(raw_value, lookup);
        let trimmed = expanded.trim();
        let valid_name =
            reqwest::header::HeaderName::from_bytes(raw_name.trim().as_bytes()).is_ok();
        let valid_value =
            trimmed.is_ascii() && reqwest::header::HeaderValue::from_str(trimmed).is_ok();
        if has_unresolved || trimmed.is_empty() || !valid_name || !valid_value {
            return Err(hermes_core::AgentError::Config(format!(
                "Cannot verify rotated secrets for '{}': header '{}' is unresolved or invalid",
                crate::mcp_config::redact_display(&entry.name),
                crate::mcp_config::redact_display(raw_name)
            )));
        }
    }
    let client = mcp_auth::build_probe_client_builder(&target)
        .build()
        .map_err(|err| hermes_core::AgentError::Io(format!("failed to build HTTP probe: {err}")))?;
    let mcp_auth_path = config_dir.join(mcp_auth::MCP_AUTH_FILENAME);
    let probe_opts = mcp_auth::McpHttpProbeOptions {
        allow_auth: entry.enabled,
        is_oauth: entry.uses_oauth(),
        headers: &entry.headers,
        env_overrides: Some(ephemeral_env),
    };
    match mcp_auth::probe_mcp_http_server_with_headers(
        &client,
        config_dir,
        &mcp_auth_path,
        &entry.name,
        &expanded_url,
        &probe_opts,
    )
    .await?
    {
        mcp_auth::McpProbeOutcome::Reachable(403) => Err(hermes_core::AgentError::Config(format!(
            "MCP server '{}': credentials rejected (HTTP 403)",
            crate::mcp_config::redact_display(&entry.name)
        ))),
        mcp_auth::McpProbeOutcome::Reachable(_) => Ok(()),
        mcp_auth::McpProbeOutcome::NeedsAuth { detail, .. } => {
            Err(hermes_core::AgentError::Config(detail))
        }
        mcp_auth::McpProbeOutcome::Unreachable(detail) => Err(hermes_core::AgentError::Io(detail)),
    }
}

async fn handle_mcp_login(
    config_dir: &Path,
    selected: Option<String>,
) -> Result<(), hermes_core::AgentError> {
    let mcp_auth_path = config_dir.join(mcp_auth::MCP_AUTH_FILENAME);
    let srv = selected.ok_or_else(|| {
        hermes_core::AgentError::Config(
            "Missing server name. Usage: hermes mcp login <name>".into(),
        )
    })?;
    let prepared = prepare_mcp_login(config_dir, &srv).await?;
    let rotation_plan = (!prepared.entry.uses_oauth())
        .then(|| {
            let saved_env = load_dotenv_map(&config_dir.join(".env"));
            build_secret_rotation_plan(&prepared.entry, &saved_env)
        })
        .flatten();
    if let Some(plan) = rotation_plan {
        let submitted = read_rotation_values(&plan)?;
        let dir = config_dir.to_path_buf();
        let entry = prepared.entry.clone();
        rotate_server_secrets_with_probe(config_dir, &prepared.entry, &submitted, |env_map| {
            async move { probe_rotated_http_entry(&dir, &entry, &env_map).await }
        })
        .await?;
        println!(
            "Rotated MCP secrets for '{}' in {}",
            crate::mcp_config::redact_display(&srv),
            config_dir.join(".env").display()
        );
        return Ok(());
    }
    if prepared.entry.uses_header_auth() {
        return guard_oauth_authorize_entry(&prepared.entry);
    }
    let token = read_mcp_login_token(&srv, prepared.ambiguous_env_key)?;
    commit_mcp_login_token(
        config_dir,
        &srv,
        token,
        prepared.server_url,
        prepared.generation,
    )
    .await?;
    println!(
        "Stored MCP auth token for '{}' in {}",
        crate::mcp_config::redact_display(&srv),
        mcp_auth_path.display()
    );
    Ok(())
}

#[cfg(test)]
#[path = "mcp_hardening_tests.rs"]
mod mcp_hardening_tests;
#[cfg(test)]
#[path = "mcp_rotation_tests.rs"]
mod mcp_rotation_tests;
