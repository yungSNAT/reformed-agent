//! Release version check against GitHub, and `update --apply`, which installs the
//! newest release over this binary after the checks `scripts/install.sh` makes.

use std::ffi::OsStr;
use std::fs::File;
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use hermes_core::AgentError;
use serde::Deserialize;
use sha2::{Digest, Sha256};

const DEFAULT_REPO: &str = "yungSNAT/reformed-agent";
/// The executable's name inside every release archive.
const PACKAGED_NAME: &str = "hermes";
const MAX_RELEASE_BYTES: usize = 1 << 20;
const MAX_SUMS_BYTES: usize = 64 << 10;
const MAX_BUNDLE_BYTES: usize = 1 << 20;
const MAX_ARCHIVE_BYTES: usize = 256 << 20;
const MAX_REDIRECTS: usize = 10;

#[cfg(all(target_os = "linux", target_arch = "x86_64", target_env = "gnu"))]
const ASSET: Option<&str> = Some("hermes-linux-x86_64.tar.gz");
#[cfg(all(target_os = "linux", target_arch = "x86_64", target_env = "musl"))]
const ASSET: Option<&str> = Some("hermes-linux-x86_64-musl.tar.gz");
#[cfg(all(target_os = "linux", target_arch = "aarch64", target_env = "gnu"))]
const ASSET: Option<&str> = Some("hermes-linux-aarch64.tar.gz");
#[cfg(all(target_os = "macos", target_arch = "x86_64"))]
const ASSET: Option<&str> = Some("hermes-macos-x86_64.tar.gz");
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
const ASSET: Option<&str> = Some("hermes-macos-aarch64.tar.gz");
#[cfg(not(any(
    all(target_os = "linux", target_arch = "x86_64", target_env = "gnu"),
    all(target_os = "linux", target_arch = "x86_64", target_env = "musl"),
    all(target_os = "linux", target_arch = "aarch64", target_env = "gnu"),
    all(
        target_os = "macos",
        any(target_arch = "x86_64", target_arch = "aarch64")
    ),
)))]
const ASSET: Option<&str> = None;

#[derive(Debug, Deserialize)]
struct GitHubRelease {
    tag_name: String,
    html_url: String,
    name: Option<String>,
    #[serde(default)]
    prerelease: bool,
}

fn normalize_version(tag: &str) -> String {
    tag.trim().trim_start_matches('v').to_string()
}

/// Compare `tag_name` from GitHub with this binary's `CARGO_PKG_VERSION`.
pub async fn check_for_updates() -> Result<String, AgentError> {
    let repo = std::env::var("HERMES_UPDATE_REPO").unwrap_or_else(|_| DEFAULT_REPO.to_string());
    let url = format!("https://api.github.com/repos/{}/releases/latest", repo);

    let client = reqwest::Client::builder()
        .user_agent(format!("hermes-agent-ultra/{}", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|e| AgentError::Io(e.to_string()))?;

    check_release(client.get(&url), &repo).await
}

async fn check_release(request: reqwest::RequestBuilder, repo: &str) -> Result<String, AgentError> {
    let resp = request
        .header("Accept", "application/vnd.github+json")
        .send()
        .await
        .map_err(|e| AgentError::Io(format!("Update check HTTP error: {e}")))?;

    if resp.status() == reqwest::StatusCode::NOT_FOUND {
        return Ok(format!(
            "No published GitHub release found for repository '{}'.\n\
             Override with HERMES_UPDATE_REPO if needed.",
            repo
        ));
    }

    if !resp.status().is_success() {
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        return Ok(format!(
            "Could not reach GitHub releases for '{}': {} — {}\n\
             Set HERMES_UPDATE_REPO if your fork uses a different path.",
            repo, status, body
        ));
    }

    let rel: GitHubRelease = resp
        .json()
        .await
        .map_err(|e| AgentError::Io(format!("Update check parse error: {e}")))?;

    let remote = normalize_version(&rel.tag_name);
    let current = env!("CARGO_PKG_VERSION").to_string();

    if remote == current {
        Ok(format!(
            "Hermes v{} is up to date with latest GitHub release {} ({}).",
            current, rel.tag_name, rel.html_url
        ))
    } else {
        Ok(format!(
            "Hermes local version: {}\n\
             Latest GitHub release: {} ({}) — {}\n\
             See {} for release notes and install instructions.",
            current,
            rel.tag_name,
            rel.name.as_deref().unwrap_or(""),
            rel.html_url,
            rel.html_url
        ))
    }
}

const COSIGN_MISSING: &str = "cosign is not on PATH, so the release signature cannot be \
     checked and nothing was installed. Install cosign 3.0 or later \
     (https://docs.sigstore.dev/cosign/system_config/installation/) and run \
     `hermes-ultra update --apply` again, or reinstall with scripts/install.sh.";

fn refused(reason: impl std::fmt::Display) -> AgentError {
    AgentError::Io(format!("Refusing to update: {reason}"))
}

/// Download, verify and install the newest release over this binary (`update --apply`).
pub async fn apply_update() -> Result<String, AgentError> {
    let repo = std::env::var("HERMES_UPDATE_REPO").unwrap_or_else(|_| DEFAULT_REPO.to_string());
    let exe = std::env::current_exe()
        .and_then(std::fs::canonicalize)
        .map_err(|e| AgentError::Io(format!("cannot locate this binary: {e}")))?;
    Updater::github(repo).apply(&exe).await
}

/// Where releases come from and how the binary is swapped. Outside tests only
/// [`Updater::github`] builds one, so production downloads are HTTPS to GitHub alone.
struct Updater {
    api: String,
    download: String,
    hosts: Vec<String>,
    https_only: bool,
    repo: String,
    current: &'static str,
    asset: Option<&'static str>,
    cosign: PathBuf,
    rename: fn(&Path, &Path) -> std::io::Result<()>,
}

impl Updater {
    fn github(repo: String) -> Self {
        Self {
            api: "https://api.github.com".into(),
            download: "https://github.com".into(),
            // Release downloads redirect from github.com to GitHub's asset hosts.
            hosts: [
                "api.github.com",
                "github.com",
                "objects.githubusercontent.com",
                "release-assets.githubusercontent.com",
            ]
            .map(String::from)
            .to_vec(),
            https_only: true,
            repo,
            current: env!("CARGO_PKG_VERSION"),
            asset: ASSET,
            cosign: PathBuf::from("cosign"),
            rename: |from, to| std::fs::rename(from, to),
        }
    }

    fn client(&self) -> Result<reqwest::Client, AgentError> {
        let (hosts, https_only) = (self.hosts.clone(), self.https_only);
        // No token, cookie or credential is ever attached to these requests.
        reqwest::Client::builder()
            .user_agent(format!("hermes-agent-ultra/{}", env!("CARGO_PKG_VERSION")))
            .connect_timeout(Duration::from_secs(15))
            .timeout(Duration::from_secs(600))
            .redirect(reqwest::redirect::Policy::custom(move |attempt| {
                if attempt.previous().len() < MAX_REDIRECTS
                    && allowed(&hosts, https_only, attempt.url())
                {
                    attempt.follow()
                } else {
                    attempt.error("redirect refused")
                }
            }))
            .build()
            .map_err(|e| AgentError::Io(e.to_string()))
    }

    async fn apply(&self, exe: &Path) -> Result<String, AgentError> {
        let asset = self.asset.ok_or_else(|| {
            refused(
                "there is no release build for this platform; on Windows run \
                 scripts/install.ps1 again, elsewhere build from source",
            )
        })?;
        if !valid_repo(&self.repo) {
            return Err(refused(format!(
                "{:?} is not an owner/name repository",
                self.repo
            )));
        }
        if let Some(manager) = package_manager(exe) {
            return Err(refused(format!(
                "{} is managed by {manager}; update it there",
                exe.display()
            )));
        }
        let dir = exe.parent().unwrap_or(Path::new("."));
        // Created before any download, so an unwritable folder refuses early.
        let staging = tempfile::Builder::new()
            .prefix(".hermes-update-")
            .tempfile_in(dir)
            .map_err(|e| {
                refused(format!(
                    "cannot write to {} ({e}); reinstall with scripts/install.sh --dir <folder you own>",
                    dir.display()
                ))
            })?;

        let client = self.client()?;
        let latest_url = format!("{}/repos/{}/releases/latest", self.api, self.repo);
        let latest = fetch(
            &client,
            &latest_url,
            "the latest release",
            MAX_RELEASE_BYTES,
        )
        .await?;
        let release: GitHubRelease = serde_json::from_slice(&latest)
            .map_err(|e| AgentError::Io(format!("Update check parse error: {e}")))?;
        let tag = release.tag_name;
        let current = parse_version(self.current).ok_or_else(|| {
            refused(format!(
                "this build's version {} is not plain",
                self.current
            ))
        })?;
        let newest = match parse_version(&tag) {
            Some(version) if !release.prerelease => version,
            _ => {
                return Err(refused(format!(
                    "{tag:?} is a prerelease or not a plain MAJOR.MINOR.PATCH release; \
                     install it with scripts/install.sh if you want it"
                )))
            }
        };
        if newest == current {
            return Ok(format!(
                "Hermes v{} is already the latest release ({tag}); nothing changed.",
                self.current
            ));
        }
        if newest < current {
            return Err(refused(format!(
                "{tag} is older than v{}; to downgrade, run scripts/install.sh {tag}",
                self.current
            )));
        }
        if newest[0] != current[0] {
            return Err(refused(format!(
                "{tag} is a new major version; read its release notes, then run scripts/install.sh {tag}"
            )));
        }

        let base = format!("{}/{}/releases/download/{tag}", self.download, self.repo);
        let sums = fetch(
            &client,
            &format!("{base}/SHA256SUMS"),
            "SHA256SUMS",
            MAX_SUMS_BYTES,
        )
        .await?;
        let bundle_url = format!("{base}/SHA256SUMS.sigstore.json");
        let bundle = fetch(
            &client,
            &bundle_url,
            "the SHA256SUMS signature",
            MAX_BUNDLE_BYTES,
        )
        .await?;
        let work = tempfile::tempdir().map_err(|e| AgentError::Io(e.to_string()))?;
        self.verify_signature(work.path(), &sums, &bundle, &tag)?;
        let expected = expected_sha256(&sums, asset)?;
        let archive = fetch(
            &client,
            &format!("{base}/{asset}"),
            asset,
            MAX_ARCHIVE_BYTES,
        )
        .await?;
        let actual = hex::encode(Sha256::digest(&archive));
        if actual != expected {
            return Err(refused(format!(
                "{asset} does not match SHA256SUMS (expected {expected}, got {actual})"
            )));
        }
        let binary = extract_binary(&archive, work.path())?;

        let mut previous = exe.as_os_str().to_owned();
        previous.push(".previous");
        let previous = PathBuf::from(previous);
        let staged = stage(staging, &binary, exe, &previous).map_err(|e| {
            refused(format!(
                "could not stage the new binary ({e}); {} is unchanged",
                exe.display()
            ))
        })?;
        (self.rename)(&staged, exe).map_err(|e| {
            refused(format!(
                "could not move the new binary into place ({e}); {} is unchanged",
                exe.display()
            ))
        })?;
        Ok(format!(
            "Updated Hermes v{} to {tag} at {}.\nThe previous binary is kept at {}; \
             to roll back, move it back over {}.",
            self.current,
            exe.display(),
            previous.display(),
            exe.display()
        ))
    }

    /// Runs `cosign verify-blob` with the identity and issuer `scripts/install.sh` uses.
    fn verify_signature(
        &self,
        work: &Path,
        sums: &[u8],
        bundle: &[u8],
        tag: &str,
    ) -> Result<(), AgentError> {
        let sums_path = work.join("SHA256SUMS");
        let bundle_path = work.join("SHA256SUMS.sigstore.json");
        std::fs::write(&sums_path, sums)
            .and_then(|()| std::fs::write(&bundle_path, bundle))
            .map_err(|e| AgentError::Io(e.to_string()))?;
        let identity = format!(
            "^https://github\\.com/{}/\\.github/workflows/release\\.yml@refs/tags/{}$",
            regex_escape(&self.repo),
            regex_escape(tag)
        );
        let output = std::process::Command::new(&self.cosign)
            .arg("verify-blob")
            .arg("--bundle")
            .arg(&bundle_path)
            .args(["--certificate-identity-regexp", &identity])
            .args([
                "--certificate-oidc-issuer",
                "https://token.actions.githubusercontent.com",
            ])
            .arg(&sums_path)
            .output();
        match output {
            Ok(output) if output.status.success() => Ok(()),
            Ok(output) => Err(refused(format!(
                "SHA256SUMS is not signed by {}'s release workflow for {tag} \
                 (current releases need cosign 3.0 or later):\n{}{}",
                self.repo,
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            ))),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Err(refused(COSIGN_MISSING)),
            Err(e) => Err(refused(format!("could not run cosign: {e}"))),
        }
    }
}

fn allowed(hosts: &[String], https_only: bool, url: &reqwest::Url) -> bool {
    (url.scheme() == "https" || (!https_only && url.scheme() == "http"))
        && url
            .host_str()
            .is_some_and(|host| hosts.iter().any(|allowed| allowed == host))
}

/// Reads at most `limit` bytes; any status but success refuses.
async fn fetch(
    client: &reqwest::Client,
    url: &str,
    what: &str,
    limit: usize,
) -> Result<Vec<u8>, AgentError> {
    let mut response = client.get(url).send().await.map_err(|e| {
        if e.is_redirect() {
            refused(format!(
                "a redirect for {what} left the GitHub release hosts or went past {MAX_REDIRECTS} hops"
            ))
        } else {
            AgentError::Io(format!("could not download {what}: {e}"))
        }
    })?;
    if !response.status().is_success() {
        return Err(refused(format!(
            "{what} is not available ({})",
            response.status()
        )));
    }
    let mut body = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|e| AgentError::Io(format!("could not download {what}: {e}")))?
    {
        if chunk.len() > limit - body.len() {
            return Err(refused(format!("{what} is larger than {limit} bytes")));
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

/// `v?MAJOR.MINOR.PATCH` with digits only, so a tag is also a safe URL path segment.
fn parse_version(text: &str) -> Option<[u64; 3]> {
    let mut parts = text.strip_prefix('v').unwrap_or(text).split('.');
    let mut next = || {
        parts
            .next()
            .filter(|part| part.bytes().all(|b| b.is_ascii_digit()))?
            .parse::<u64>()
            .ok()
    };
    let version = [next()?, next()?, next()?];
    parts.next().is_none().then_some(version)
}

fn valid_repo(repo: &str) -> bool {
    let segment = |part: Option<&str>| {
        part.is_some_and(|part| {
            !matches!(part, "" | "." | "..")
                && part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
        })
    };
    let mut parts = repo.split('/');
    segment(parts.next()) && segment(parts.next()) && parts.next().is_none()
}

/// Homebrew keeps binaries under a `Cellar` folder (`/home/linuxbrew` on Linux); Nix under
/// `/nix/store`; distribution packages in the system folders. `/usr/local/bin`, where
/// `install.sh` puts root installs, is not a package manager's.
fn package_manager(exe: &Path) -> Option<&'static str> {
    if exe.components().any(|part| part.as_os_str() == "Cellar")
        || exe.starts_with("/home/linuxbrew")
    {
        Some("Homebrew (run `brew upgrade`)")
    } else if exe.starts_with("/nix/store") {
        Some("Nix")
    } else if ["/usr/bin", "/usr/sbin", "/bin", "/sbin", "/snap"]
        .iter()
        .any(|dir| exe.starts_with(dir))
    {
        Some("the system package manager")
    } else {
        None
    }
}

/// Escapes as `regex_escape` in `scripts/install.sh` does, so cosign gets the same pattern.
fn regex_escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if "[]\\.*^$(){}+?|".contains(c) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// Strict `sha256sum` output: every line `<64 hex>  <name>` or `<64 hex> *<name>`.
fn expected_sha256(sums: &[u8], asset: &str) -> Result<String, AgentError> {
    let malformed = || refused("SHA256SUMS has a malformed line");
    let mut found = None;
    for line in String::from_utf8_lossy(sums).lines() {
        let hash = line
            .get(..64)
            .filter(|hash| hash.bytes().all(|b| b.is_ascii_hexdigit()))
            .ok_or_else(malformed)?;
        let name = line
            .get(64..)
            .and_then(|rest| rest.strip_prefix("  ").or_else(|| rest.strip_prefix(" *")))
            .ok_or_else(malformed)?;
        if name == asset && found.replace(hash.to_ascii_lowercase()).is_some() {
            return Err(refused(format!("SHA256SUMS lists {asset} more than once")));
        }
    }
    found.ok_or_else(|| refused(format!("{asset} is not listed in SHA256SUMS")))
}

/// Writes the archive's single regular file `hermes` into `work` and nothing else; any
/// other entry (path, link, device, duplicate or oversized) refuses the whole archive.
fn extract_binary(archive: &[u8], work: &Path) -> Result<PathBuf, AgentError> {
    let damaged = |e: std::io::Error| refused(format!("the release archive is damaged: {e}"));
    let target = work.join(PACKAGED_NAME);
    let mut found = false;
    let mut tar = tar::Archive::new(flate2::read::GzDecoder::new(archive));
    for entry in tar.entries().map_err(damaged)? {
        let mut entry = entry.map_err(damaged)?;
        let path = entry.path().map_err(damaged)?.into_owned();
        let expected = path
            .components()
            .eq([Component::Normal(OsStr::new(PACKAGED_NAME))]);
        if !expected
            || found
            || !entry.header().entry_type().is_file()
            || entry.size() > MAX_ARCHIVE_BYTES as u64
        {
            return Err(refused(format!(
                "the release archive holds an unexpected entry {path:?}; \
                 only one regular file named {PACKAGED_NAME} is allowed"
            )));
        }
        found = true;
        let mut file = File::create_new(&target).map_err(|e| AgentError::Io(e.to_string()))?;
        std::io::copy(&mut entry, &mut file).map_err(damaged)?;
    }
    if found {
        Ok(target)
    } else {
        Err(refused(format!(
            "the release archive has no {PACKAGED_NAME} binary"
        )))
    }
}

/// Fills the staging file beside `exe` with the new binary under the old one's
/// permissions, then keeps a rollback copy of the old binary.
fn stage(
    mut staging: tempfile::NamedTempFile,
    binary: &Path,
    exe: &Path,
    previous: &Path,
) -> std::io::Result<tempfile::TempPath> {
    std::io::copy(&mut File::open(binary)?, staging.as_file_mut())?;
    staging
        .as_file()
        .set_permissions(std::fs::metadata(exe)?.permissions())?;
    staging.as_file().sync_all()?;
    std::fs::copy(exe, previous)?;
    Ok(staging.into_temp_path())
}

#[cfg(test)]
mod tests;
