use std::path::Path;

const SKILLS_HUB_PUBLISH_URL: &str = "https://agentskills.io/api/v1/skills";
const SKILLS_HUB_ERROR_BODY_MAX_BYTES: usize = 32 * 1024;
const SKILLS_HUB_TIMEOUTS_SECS: (u64, u64) = (15, 60);

struct PublishMeta {
    name: String,
    version: String,
    description: String,
    category: String,
}

fn parse_publish_frontmatter(content: &str) -> Result<PublishMeta, Vec<&'static str>> {
    let (fm, _body) = hermes_tools::tools::skill_utils::parse_frontmatter(content);
    let field = |k: &str| fm.get(k).and_then(|v| v.as_str()).map(str::to_owned);
    let (name, version, description, category) = (
        field("name"),
        field("version"),
        field("description"),
        field("category"),
    );
    let missing: Vec<&'static str> = [
        ("name", name.is_some()),
        ("version", version.is_some()),
        ("description", description.is_some()),
        ("category", category.is_some()),
    ]
    .into_iter()
    .filter_map(|(label, present)| (!present).then_some(label))
    .collect();
    match (name, version, description, category) {
        (Some(name), Some(version), Some(description), Some(category)) => Ok(PublishMeta {
            name,
            version,
            description,
            category,
        }),
        _ => Err(missing),
    }
}

fn build_publish_multipart(
    tar_buf: Vec<u8>,
    meta: &PublishMeta,
) -> Result<reqwest::multipart::Form, hermes_core::AgentError> {
    let metadata = serde_json::json!({
        "name": meta.name,
        "version": meta.version,
        "description": meta.description,
        "category": meta.category,
    });
    let tarball_part = reqwest::multipart::Part::bytes(tar_buf)
        .file_name(format!("{}-{}.tar.gz", meta.name, meta.version))
        .mime_str("application/gzip")
        .map_err(|e| hermes_core::AgentError::Config(format!("Invalid tarball MIME type: {e}")))?;
    let metadata_part = reqwest::multipart::Part::text(metadata.to_string())
        .mime_str("application/json")
        .map_err(|e| hermes_core::AgentError::Config(format!("Invalid metadata MIME type: {e}")))?;
    Ok(reqwest::multipart::Form::new()
        .part("tarball", tarball_part)
        .part("metadata", metadata_part))
}

fn sanitize_publish_error(bytes: &[u8], truncated: bool, hub_token: &str) -> String {
    let mut text = String::from_utf8_lossy(bytes).replace(hub_token, "[REDACTED]");
    if truncated {
        text.push_str("...[truncated]");
    }
    text
}

async fn write_publish_response(
    resp: reqwest::Response,
    meta: &PublishMeta,
    hub_token: &str,
    out: &mut dyn std::fmt::Write,
) {
    let status = resp.status();
    if status.is_success() {
        let _ = writeln!(out, "  ✓ Published successfully!");
        let _ = writeln!(out, "  URL: https://agentskills.io/skills/{}", meta.name);
    } else if status == reqwest::StatusCode::CONFLICT {
        let _ = writeln!(
            out,
            "  ✗ Version {} already exists on Skills Hub.",
            meta.version
        );
        let _ = writeln!(
            out,
            "    Bump the version in SKILL.md frontmatter and try again."
        );
    } else if status == reqwest::StatusCode::UNAUTHORIZED {
        let _ = writeln!(out, "  ✗ Unauthorized. Hub token may be expired.");
        let _ = writeln!(out, "    Run `hermes login hub` to re-authenticate.");
    } else if status.is_redirection() {
        let _ = writeln!(
            out,
            "  ✗ Upload rejected: unexpected redirect (HTTP {status})."
        );
    } else {
        let (bytes, truncated) =
            crate::http_client::read_bounded_body(resp, SKILLS_HUB_ERROR_BODY_MAX_BYTES)
                .await
                .unwrap_or_default();
        let body = sanitize_publish_error(&bytes, truncated, hub_token);
        let _ = writeln!(out, "  ✗ Upload failed (HTTP {status}): {body}");
    }
}

fn prepare_publish_client(
    endpoint_url: &str,
    hub_token: &str,
) -> Result<(reqwest::Client, reqwest::Url), hermes_core::AgentError> {
    if hub_token.is_empty() || hub_token.chars().any(char::is_control) {
        return Err(hermes_core::AgentError::Config(
            "Invalid hub token: token is empty or contains control characters.".into(),
        ));
    }
    let (url, loopback) =
        crate::http_client::parse_endpoint_url(endpoint_url).map_err(|reason| {
            hermes_core::AgentError::Config(format!("Invalid Skills Hub URL: {reason}"))
        })?;
    let client = crate::http_client::build_http_client(
        reqwest::redirect::Policy::none(),
        loopback,
        SKILLS_HUB_TIMEOUTS_SECS,
    )
    .map_err(crate::http_client::map_client_err)?;
    Ok((client, url))
}

async fn upload_skill_to_endpoint(
    endpoint_url: &str,
    hub_token: &str,
    tar_buf: Vec<u8>,
    meta: &PublishMeta,
    out: &mut dyn std::fmt::Write,
) -> Result<(), hermes_core::AgentError> {
    let (client, url) = prepare_publish_client(endpoint_url, hub_token)?;
    let form = build_publish_multipart(tar_buf, meta)?;
    let _ = writeln!(out, "  Uploading to Skills Hub...");
    match client
        .post(url)
        .bearer_auth(hub_token)
        .multipart(form)
        .send()
        .await
    {
        Ok(resp) => write_publish_response(resp, meta, hub_token, out).await,
        Err(err) => {
            let msg = err.without_url().to_string();
            let safe = sanitize_publish_error(msg.as_bytes(), false, hub_token);
            let _ = writeln!(out, "  ✗ Could not reach Skills Hub: {safe}");
        }
    }
    Ok(())
}

async fn load_publish_package<F>(
    skill_name: &str,
    skills_dir: &Path,
    pack_tarball: F,
    out: &mut dyn std::fmt::Write,
) -> Result<Option<(PublishMeta, Vec<u8>)>, hermes_core::AgentError>
where
    F: FnOnce(&str, &Path) -> Result<Vec<u8>, hermes_core::AgentError>,
{
    let skill_path = skills_dir.join(skill_name);
    if !tokio::fs::try_exists(&skill_path).await.unwrap_or(false) {
        return Err(hermes_core::AgentError::Config(format!(
            "Skill '{skill_name}' not found."
        )));
    }
    let _ = writeln!(out, "Publishing skill '{skill_name}' to Skills Hub...");
    let _ = writeln!(out, "  Source: {}", skill_path.display());

    let skill_md = skill_path.join("SKILL.md");
    if !tokio::fs::try_exists(&skill_md).await.unwrap_or(false) {
        let _ = writeln!(out, "  ✗ Missing SKILL.md: required for publishing.");
        return Ok(None);
    }
    let content = tokio::fs::read_to_string(&skill_md)
        .await
        .map_err(|e| hermes_core::AgentError::Io(format!("Read error: {e}")))?;
    let meta = match parse_publish_frontmatter(&content) {
        Ok(meta) => meta,
        Err(missing) => {
            let _ = writeln!(
                out,
                "  ✗ SKILL.md frontmatter must include: name, version, description, category"
            );
            let _ = writeln!(out, "    Missing: {}", missing.join(", "));
            return Ok(None);
        }
    };
    let _ = writeln!(
        out,
        "  ✓ name={}, version={}, category={}",
        meta.name, meta.version, meta.category
    );
    let _ = writeln!(out, "  ✓ description: {}", meta.description);
    let tar_buf = pack_tarball(skill_name, &skill_path)?;
    let _ = writeln!(out, "  ✓ Packaged {} bytes", tar_buf.len());
    Ok(Some((meta, tar_buf)))
}

async fn load_hub_token(
    hub_home: &Path,
    out: &mut dyn std::fmt::Write,
) -> Result<Option<String>, hermes_core::AgentError> {
    let token_path = hub_home.join("hub_token");
    if !tokio::fs::try_exists(&token_path).await.unwrap_or(false) {
        let _ = writeln!(out, "  ✗ No hub token found at {}", token_path.display());
        let _ = writeln!(
            out,
            "    Run `hermes login hub` to authenticate with Skills Hub."
        );
        return Ok(None);
    }
    let token = tokio::fs::read_to_string(&token_path)
        .await
        .map_err(|e| hermes_core::AgentError::Io(format!("Token read error: {e}")))?
        .trim()
        .to_string();
    Ok(Some(token))
}

async fn run_publish<F>(
    name: Option<String>,
    skills_dir: &Path,
    hub_home: &Path,
    endpoint_url: &str,
    pack_tarball: F,
    out: &mut dyn std::fmt::Write,
) -> Result<(), hermes_core::AgentError>
where
    F: FnOnce(&str, &Path) -> Result<Vec<u8>, hermes_core::AgentError>,
{
    let skill_name = name.ok_or_else(|| {
        hermes_core::AgentError::Config(
            "Missing skill name. Usage: hermes skills publish <name>".into(),
        )
    })?;
    let Some((meta, tar_buf)) =
        load_publish_package(&skill_name, skills_dir, pack_tarball, out).await?
    else {
        return Ok(());
    };
    let Some(hub_token) = load_hub_token(hub_home, out).await? else {
        return Ok(());
    };
    upload_skill_to_endpoint(endpoint_url, &hub_token, tar_buf, &meta, out).await
}

pub(crate) async fn run<F>(
    name: Option<String>,
    skills_dir: &Path,
    pack_tarball: F,
) -> Result<(), hermes_core::AgentError>
where
    F: FnOnce(&str, &Path) -> Result<Vec<u8>, hermes_core::AgentError>,
{
    let home = hermes_config::hermes_home();
    let mut out = WriteThrough(std::io::stdout());
    run_publish(
        name,
        skills_dir,
        &home,
        SKILLS_HUB_PUBLISH_URL,
        pack_tarball,
        &mut out,
    )
    .await
}

/// Writes each progress line to the wrapped stream as soon as it is formatted.
struct WriteThrough<W>(W);

impl<W: std::io::Write> std::fmt::Write for WriteThrough<W> {
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        let res = self.0.write_all(s.as_bytes()).and_then(|()| self.0.flush());
        res.map_err(|_| std::fmt::Error)
    }
}

#[cfg(test)]
#[path = "publish_sec_tests.rs"]
mod tests;
