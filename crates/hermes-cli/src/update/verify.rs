//! The release signature (`cosign`), the `SHA256SUMS` list, and running a helper
//! program under a time limit.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};
use std::time::Duration;

use hermes_core::AgentError;

use super::{refused, DEFAULT_REPO};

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
    command.stdin(Stdio::null()).kill_on_drop(true);
    match tokio::time::timeout(limit, command.output()).await {
        Ok(Ok(output)) => Ok(output),
        Ok(Err(e)) => Err(format!("could not run ({e})")),
        Err(_) => Err(format!("did not finish within {} s", limit.as_secs())),
    }
}

/// Runs `cosign verify-blob` with the identity and issuer `scripts/install.sh` uses.
pub(super) async fn signature(
    cosign: &Path,
    limit: Duration,
    sums: &[u8],
    bundle: &[u8],
    tag: &str,
) -> Result<(), AgentError> {
    let (_work, sums_path, bundle_path) = write_inputs(sums, bundle)?;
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

/// Writes cosign's inputs into a fresh folder only this user can open.
fn write_inputs(
    sums: &[u8],
    bundle: &[u8],
) -> Result<(tempfile::TempDir, PathBuf, PathBuf), AgentError> {
    let mut private = tempfile::Builder::new();
    #[cfg(unix)]
    private.permissions(std::os::unix::fs::PermissionsExt::from_mode(0o700));
    let work = private
        .prefix("hermes-update-")
        .tempdir()
        .map_err(|e| AgentError::Io(e.to_string()))?;
    let sums_path = work.path().join("SHA256SUMS");
    let bundle_path = work.path().join("SHA256SUMS.sigstore.json");
    std::fs::write(&sums_path, sums)
        .and_then(|()| std::fs::write(&bundle_path, bundle))
        .map_err(|e| AgentError::Io(e.to_string()))?;
    Ok((work, sums_path, bundle_path))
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
