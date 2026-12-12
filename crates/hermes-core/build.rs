use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-env-changed=HERMES_BUILD_GIT_SHA");
    println!("cargo:rerun-if-env-changed=GITHUB_SHA");

    if let Ok(build_sha) = std::env::var("HERMES_BUILD_GIT_SHA") {
        let trimmed = build_sha.trim();
        if !trimmed.is_empty() {
            println!(
                "cargo:rustc-env=HERMES_BUILD_GIT_SHA={}",
                short_sha(trimmed)
            );
        }
        return;
    }

    if let Ok(github_sha) = std::env::var("GITHUB_SHA") {
        let trimmed = github_sha.trim();
        if !trimmed.is_empty() {
            println!(
                "cargo:rustc-env=HERMES_BUILD_GIT_SHA={}",
                short_sha(trimmed)
            );
            return;
        }
    }

    let manifest_dir = PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").unwrap_or_default());
    if let Some(sha) = checkout_sha(&manifest_dir.join("../..")) {
        println!("cargo:rustc-env=HERMES_BUILD_GIT_SHA={sha}");
    }
}

fn short_sha(raw: &str) -> String {
    raw.chars().take(12).collect()
}

fn checkout_sha(root: &Path) -> Option<String> {
    // An unpacked source archive must not inherit an enclosing checkout's SHA.
    if !root.join(".git").exists() {
        return None;
    }
    let output = Command::new("git")
        .args([
            "rev-parse",
            "--path-format=absolute",
            "--git-path",
            "HEAD",
            "--git-common-dir",
            "--short=12",
            "HEAD",
        ])
        .current_dir(root)
        .output()
        .ok()?;
    // Even with an unborn HEAD, rev-parse prints both paths before it tries
    // to resolve the commit. Watch them so the first commit invalidates Cargo.
    let mut lines = std::str::from_utf8(&output.stdout).ok()?.lines();
    let head = Path::new(lines.next()?);
    let common = Path::new(lines.next()?);
    if !head.is_file() || !common.is_dir() {
        return None;
    }
    for path in git_watch_paths(head, common) {
        println!("cargo:rerun-if-changed={}", path.display());
    }
    if !output.status.success() {
        return None;
    }
    let sha = lines.next()?;
    if lines.next().is_some() || !sha.bytes().all(|b| b.is_ascii_hexdigit()) || sha.is_empty() {
        return None;
    }
    Some(sha.to_owned())
}

// In a linked worktree HEAD is private and branch refs are shared. Cargo
// considers a missing watch path dirty on every build.
fn git_watch_paths(head: &Path, common: &Path) -> Vec<PathBuf> {
    let mut paths = vec![head.to_owned()];
    let tables = common.join("reftable/tables.list");
    if tables.is_file() {
        paths.push(tables);
        if let Some(private) = head.parent().filter(|dir| *dir != common) {
            let local = private.join("reftable/tables.list");
            if local.is_file() {
                paths.push(local);
            }
        }
        return paths;
    }
    let contents = std::fs::read_to_string(head).unwrap_or_default();
    if let Some(reference) = contents
        .trim()
        .strip_prefix("ref: refs/heads/")
        .filter(|r| {
            !r.is_empty()
                && Path::new(r)
                    .components()
                    .all(|c| matches!(c, std::path::Component::Normal(_)))
        })
    {
        let heads = common.join("refs/heads");
        let branch = heads.join(reference);
        if branch.is_file() {
            paths.push(branch);
        } else {
            // A commit on a packed branch creates a loose ref without touching HEAD.
            paths.extend(
                [heads, common.join("packed-refs")]
                    .into_iter()
                    .filter(|p| p.exists()),
            );
        }
    }
    paths
}
