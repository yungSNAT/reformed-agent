//! The release signature (`cosign`), the `SHA256SUMS` list, and running a helper
//! program under a time limit.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};
use std::time::Duration;

use hermes_core::subprocess::CommandNoWindowExt;
use hermes_core::AgentError;
use tokio::io::{AsyncRead, AsyncReadExt};

use super::{refused, DEFAULT_REPO};

/// Upper bound on captured stdout or stderr from update helper subprocesses.
pub(super) const MAX_PROBE_OUTPUT_BYTES: usize = 256 * 1024;

/// Minimal environment variables forwarded to version probes (`cosign version`
/// and staged `binary --version`). Every other variable, including AI provider
/// keys, cloud credentials, and GitHub tokens, is stripped via `env_clear()`.
const PROBE_ENV_ALLOWLIST: [&str; 9] = [
    "PATH",
    "HOME",
    "USERPROFILE",
    "SYSTEMROOT",
    "WINDIR",
    "TEMP",
    "TMP",
    "LANG",
    "LC_ALL",
];

/// Additional proxy and TLS variables forwarded to `cosign verify-blob` beyond
/// [`PROBE_ENV_ALLOWLIST`]. All other variables, including credentials,
/// Sigstore/TUF trust-root overrides, loader hooks, and non-UTF-8 keys, are
/// cleared via `env_clear()`.
const VERIFY_ENV_EXTRA_ALLOWLIST: [&str; 10] = [
    "HTTP_PROXY",
    "http_proxy",
    "HTTPS_PROXY",
    "https_proxy",
    "NO_PROXY",
    "no_proxy",
    "ALL_PROXY",
    "all_proxy",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
];

fn key_matches(key: &str, allowed: &str, is_windows: bool) -> bool {
    key == allowed || (is_windows && key.eq_ignore_ascii_case(allowed))
}

fn is_probe_env_allowed(key: &str, is_windows: bool) -> bool {
    PROBE_ENV_ALLOWLIST
        .iter()
        .any(|allowed| key_matches(key, allowed, is_windows))
        || (is_windows && key_matches(key, "PATHEXT", true))
}

fn is_verify_env_allowed(key: &str, is_windows: bool) -> bool {
    is_probe_env_allowed(key, is_windows)
        || VERIFY_ENV_EXTRA_ALLOWLIST
            .iter()
            .any(|allowed| key_matches(key, allowed, is_windows))
}

fn filter_env_vars<I, F>(vars: I, allow: F) -> Vec<(OsString, OsString)>
where
    I: IntoIterator<Item = (OsString, OsString)>,
    F: Fn(&str) -> bool,
{
    let mut allowed = Vec::new();
    for (key, value) in vars {
        if key.to_str().is_some_and(&allow) {
            allowed.push((key, value));
        }
    }
    allowed
}

fn minimal_probe_env_from<I>(vars: I, is_windows: bool) -> Vec<(OsString, OsString)>
where
    I: IntoIterator<Item = (OsString, OsString)>,
{
    filter_env_vars(vars, |name| is_probe_env_allowed(name, is_windows))
}

fn verify_env_from<I>(vars: I, is_windows: bool) -> Vec<(OsString, OsString)>
where
    I: IntoIterator<Item = (OsString, OsString)>,
{
    filter_env_vars(vars, |name| is_verify_env_allowed(name, is_windows))
}

/// Clears a probe subprocess environment and restores only minimal system variables.
pub(super) fn apply_minimal_probe_env(command: &mut tokio::process::Command) {
    command.env_clear();
    for (key, value) in minimal_probe_env_from(std::env::vars_os(), cfg!(windows)) {
        command.env(key, value);
    }
}

fn run_io_error(err: std::io::Error) -> String {
    format!("could not run ({err})")
}

async fn read_bounded_stream<R: AsyncRead + Unpin>(
    stream: Option<R>,
    max_bytes: usize,
    label: &'static str,
) -> Result<Vec<u8>, String> {
    let Some(reader) = stream else {
        return Ok(Vec::new());
    };
    let limit = max_bytes.saturating_add(1) as u64;
    let mut buf = Vec::new();
    reader
        .take(limit)
        .read_to_end(&mut buf)
        .await
        .map_err(|err| format!("could not read {label} ({err})"))?;
    if buf.len() > max_bytes {
        return Err(format!("{label} exceeded {max_bytes} byte limit"));
    }
    Ok(buf)
}

async fn collect_bounded_output(
    child: &mut tokio::process::Child,
    max_bytes: usize,
) -> Result<Output, String> {
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let streams = tokio::try_join!(
        read_bounded_stream(stdout, max_bytes, "stdout"),
        read_bounded_stream(stderr, max_bytes, "stderr"),
    );
    let (stdout, stderr) = match streams {
        Ok(pair) => pair,
        Err(err) => {
            let _ = child.kill().await;
            return Err(err);
        }
    };
    let status = child.wait().await.map_err(run_io_error)?;
    Ok(Output {
        status,
        stdout,
        stderr,
    })
}

async fn wait_with_bounded_output<F>(
    child: &mut tokio::process::Child,
    deadline: tokio::time::Instant,
    max_bytes: usize,
    expired: F,
) -> Result<Output, String>
where
    F: FnOnce() -> String,
{
    match tokio::time::timeout_at(deadline, collect_bounded_output(child, max_bytes)).await {
        Ok(result) => result,
        Err(_) => {
            let _ = tokio::time::timeout(Duration::from_secs(2), child.kill()).await;
            Err(expired())
        }
    }
}

/// The first `name` in an absolute `PATH` folder; relative entries such as `.` are skipped.
pub(super) fn find_on_path(name: &str, path: Option<OsString>) -> Option<PathBuf> {
    std::env::split_paths(&path?)
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join(name))
        .find(|candidate| candidate.is_file())
}

/// Runs `command` with no input, killing it once `limit` passes.
pub(super) async fn run(
    mut command: tokio::process::Command,
    limit: Duration,
) -> Result<Output, String> {
    command
        .suppress_windows_console()
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    // On Unix a newly staged file can briefly have a writer. Retry only a
    // failed launch. A started process, including its output, is never replayed.
    let deadline = tokio::time::Instant::now() + limit;
    let expired = || format!("did not finish within {} s", limit.as_secs());
    let mut delay = 5;
    loop {
        if tokio::time::Instant::now() >= deadline {
            return Err(expired());
        }
        match command.spawn() {
            Ok(mut child) => {
                return wait_with_bounded_output(
                    &mut child,
                    deadline,
                    MAX_PROBE_OUTPUT_BYTES,
                    expired,
                )
                .await;
            }
            Err(e) if e.kind() == std::io::ErrorKind::ExecutableFileBusy && delay <= 80 => {
                let wake = tokio::time::Instant::now() + Duration::from_millis(delay);
                tokio::time::sleep_until(wake.min(deadline)).await;
                delay *= 2;
            }
            Err(e) => return Err(run_io_error(e)),
        }
    }
}

/// Refuses a cosign that could accept a forged signature bundle. Before 3.1.3 (2.6.5 on
/// the 2 line) `verify-blob` accepts a legacy bundle that carries a bare public key and
/// ignores the pinned identity (GHSA-fx35-mq7g-6g98), and the bundle comes from the
/// network. The releases are still signed in that legacy shape, so the bundle itself
/// cannot be refused; the program that reads it must be a fixed one.
async fn require_fixed_cosign(cosign: &Path, limit: Duration) -> Result<(), AgentError> {
    let mut command = tokio::process::Command::new(cosign);
    apply_minimal_probe_env(&mut command);
    command.arg("version");
    let output = run(command, limit)
        .await
        .map_err(|e| refused(format!("cosign at {} {e}", cosign.display())))?;
    if output.status.success() && is_fixed(&String::from_utf8_lossy(&output.stdout)) {
        return Ok(());
    }
    Err(refused(format!(
        "cosign at {} is older than 3.1.3 (2.6.5 on the 2 line) or its version could not \
         be read. Those releases can accept a forged signature (GHSA-fx35-mq7g-6g98). \
         Update cosign and run this again.",
        cosign.display()
    )))
}

/// Whether `cosign version` output has a `GitVersion:` line naming a fixed release.
fn is_fixed(output: &str) -> bool {
    let parts = output
        .lines()
        .find_map(|line| line.strip_prefix("GitVersion:"))
        .map(|v| {
            v.trim()
                .trim_start_matches('v')
                .split('.')
                .map(|part| part.parse::<u32>().ok())
                .collect::<Option<Vec<_>>>()
        });
    let Some(Some(parts)) = parts else {
        return false;
    };
    let &[major, minor, patch] = parts.as_slice() else {
        return false;
    };
    let version = (major, minor, patch);
    version >= (3, 1, 3) || ((2, 6, 5)..(3, 0, 0)).contains(&version)
}

/// Runs `cosign verify-blob` with the identity and issuer `scripts/install.sh` uses.
pub(super) async fn signature(
    cosign: &Path,
    limit: Duration,
    sums: &[u8],
    bundle: &[u8],
    tag: &str,
) -> Result<(), AgentError> {
    require_fixed_cosign(cosign, limit).await?;
    let (_work, sums_path, bundle_path, cache) = write_inputs(sums, bundle)?;
    let identity = format!(
        "^https://github\\.com/{}/\\.github/workflows/release\\.yml@refs/tags/{}$",
        regex_escape(DEFAULT_REPO),
        regex_escape(tag)
    );
    println!(
        "Checking the SHA256SUMS signature with {}",
        cosign.display()
    );
    let mut command = tokio::process::Command::new(cosign);
    command
        .arg("verify-blob")
        .arg("--bundle")
        .arg(&bundle_path)
        .args(["--certificate-identity-regexp", &identity])
        .args([
            "--certificate-oidc-issuer",
            "https://token.actions.githubusercontent.com",
        ])
        .arg(&sums_path);
    confine(&mut command, &cache);
    let output = run(command, limit)
        .await
        .map_err(|e| refused(format!("cosign at {} {e}", cosign.display())))?;
    if output.status.success() {
        return Ok(());
    }
    Err(refused(format!(
        "SHA256SUMS is not signed by {DEFAULT_REPO}'s release workflow for {tag} \
         (current releases need cosign 3.0 or later):\n{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )))
}

/// Clears inherited environment variables before `cosign verify-blob` and
/// restores only minimal system, proxy, and TLS variables whilst pinning
/// `TUF_ROOT` to `cache`, so cosign starts from its embedded root whatever
/// `$HOME` holds.
fn confine(command: &mut tokio::process::Command, cache: &Path) {
    command.env_clear();
    for (key, value) in verify_env_from(std::env::vars_os(), cfg!(windows)) {
        command.env(key, value);
    }
    command.env("TUF_ROOT", cache);
}

/// Writes cosign's inputs into a fresh folder only this user can open, with an empty
/// trust-root cache folder beside them. All go when the returned folder is dropped.
fn write_inputs(
    sums: &[u8],
    bundle: &[u8],
) -> Result<(tempfile::TempDir, PathBuf, PathBuf, PathBuf), AgentError> {
    let mut private = tempfile::Builder::new();
    #[cfg(unix)]
    private.permissions(std::os::unix::fs::PermissionsExt::from_mode(0o700));
    let work = private
        .prefix("hermes-update-")
        .tempdir()
        .map_err(|e| AgentError::Io(e.to_string()))?;
    let sums_path = work.path().join("SHA256SUMS");
    let bundle_path = work.path().join("SHA256SUMS.sigstore.json");
    let cache = work.path().join("trust-root-cache");
    std::fs::write(&sums_path, sums)
        .and_then(|()| std::fs::write(&bundle_path, bundle))
        .and_then(|()| std::fs::create_dir(&cache))
        .map_err(|e| AgentError::Io(e.to_string()))?;
    Ok((work, sums_path, bundle_path, cache))
}

/// Escapes as `regex_escape` in `scripts/install.sh` does, so cosign gets the same pattern.
pub(super) fn regex_escape(text: &str) -> String {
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
pub(super) fn expected_sha256(sums: &[u8], asset: &str) -> Result<String, AgentError> {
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

#[cfg(test)]
#[path = "verify_probe_tests.rs"]
mod verify_probe_tests;
