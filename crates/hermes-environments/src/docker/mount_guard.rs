//! Host directory guard for Docker working-directory binds and container reuse.
//!
//! Refuses binding a user home, any Hermes / Reformed Agent home, any ancestor
//! containing one, or profile state inside a Hermes home outside its work trees
//! at `/workspace` or `/host-cwd*`. Existing containers inspected before reuse
//! fail closed on unreadable mounts or unmappable Docker Desktop WSL sources.

use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};

/// Container destinations judged as host-cwd binds when inspecting an existing container.
pub(crate) const CWD_MOUNT_TARGETS: &[&str] =
    &["/workspace", "/host-cwd", "/host-cwd-2", "/host-cwd-3"];

const DESKTOP_DRIVE_PREFIXES: &[&str] = &["/run/desktop/mnt/host/", "/host_mnt/"];
const UNMAPPABLE_PREFIXES: &[&str] = &[
    "/mnt/wsl/docker-desktop-bind-mounts/",
    "/run/desktop/mnt/host/wsl/",
];

fn strip_verbatim(path: PathBuf) -> PathBuf {
    #[cfg(windows)]
    {
        if let Some(s) = path.to_str().and_then(|s| s.strip_prefix(r"\\?\")) {
            return PathBuf::from(s);
        }
    }
    path
}

fn normalize_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

pub(crate) fn resolve_path(path: &Path) -> PathBuf {
    if let Ok(canon) = std::fs::canonicalize(path) {
        return strip_verbatim(canon);
    }
    let mut cur = path.to_path_buf();
    let mut tail = Vec::new();
    while let Some(name) = cur.file_name().map(ToOwned::to_owned) {
        cur.pop();
        tail.push(name);
        if let Ok(canon) = std::fs::canonicalize(&cur) {
            let mut resolved = strip_verbatim(canon);
            for seg in tail.into_iter().rev() {
                resolved.push(seg);
            }
            return normalize_lexical(&resolved);
        }
    }
    normalize_lexical(path)
}

pub(crate) fn host_path_key(raw: &str) -> String {
    let resolved = resolve_path(Path::new(raw.trim()));
    #[allow(unused_mut)]
    let mut text = resolved.to_string_lossy().replace('\\', "/");
    #[cfg(windows)]
    {
        text.make_ascii_lowercase();
    }
    text
}

fn collect_distinct_paths(raw: impl IntoIterator<Item = PathBuf>) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for path in raw {
        let resolved = resolve_path(&path);
        if !out.contains(&resolved) {
            out.push(resolved);
        }
    }
    out
}

fn profile_root_ancestor(hermes_home: &Path) -> Option<PathBuf> {
    let parent = hermes_home.parent()?;
    (parent.file_name().and_then(|n| n.to_str()) == Some("profiles"))
        .then(|| parent.parent().map(Path::to_path_buf))
        .flatten()
}

fn user_homes() -> Vec<PathBuf> {
    let mut paths = vec![hermes_config::user_home_dir()];
    if let Some(real_home) = std::env::var_os("HERMES_REAL_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
    {
        paths.push(real_home);
    }
    collect_distinct_paths(paths)
}

fn hermes_homes(users: &[PathBuf]) -> Vec<PathBuf> {
    let active = hermes_config::hermes_home();
    let mut paths = vec![active.clone()];
    if let Some(root) = profile_root_ancestor(&active) {
        paths.push(root);
    }
    for user in users {
        paths.push(user.join(".reformed-agent"));
        paths.push(user.join(".hermes"));
        paths.push(user.join(".hermes-agent-ultra"));
        if let Ok(extra) = hermes_config::paths::protected_agent_homes(user) {
            paths.extend(extra);
        }
    }
    collect_distinct_paths(paths)
}

fn is_work_tree(rel: &Path) -> bool {
    let mut parts: Vec<&str> = rel
        .components()
        .filter_map(|c| c.as_os_str().to_str())
        .collect();
    if parts.first() == Some(&"profiles") {
        if parts.len() < 2 {
            return false;
        }
        parts.drain(..2);
    }
    matches!(
        parts.as_slice(),
        ["hermes-agent", ..]
            | ["workspace", ..]
            | ["kanban", "workspaces", _, ..]
            | ["kanban", "boards", _, "workspaces", _, ..]
            | ["sandboxes", "docker", _, "workspace", ..]
    )
}

/// Why `host_dir` must not be bound read-write as the container's working directory,
/// or `None` when mounting it is permitted.
pub(crate) fn host_cwd_mount_refusal(host_dir: &Path) -> Option<String> {
    let source = resolve_path(host_dir);
    let users = user_homes();
    let hermes = hermes_homes(&users);
    let groups = [("a Hermes home", &hermes), ("the home directory", &users)];
    for (label, homes) in groups {
        if let Some(home) = homes.iter().find(|h| **h == source) {
            return Some(format!("it is {label} ({})", home.display()));
        }
    }
    for (label, homes) in groups {
        if let Some(home) = homes.iter().find(|h| h.starts_with(&source)) {
            return Some(format!("it contains {label} ({})", home.display()));
        }
    }
    for home in &hermes {
        if let Ok(rel) = source.strip_prefix(home) {
            if !is_work_tree(rel) {
                return Some(format!(
                    "it is inside the Hermes home ({}) outside its work trees",
                    home.display()
                ));
            }
        }
    }
    None
}

/// Parses `host:/container[:mode]` into `(host_path_key, trimmed_dest, writable)`.
pub(crate) fn parse_volume_spec(spec: &str) -> Option<(String, String, bool)> {
    let trimmed = spec.trim();
    let bytes = trimmed.as_bytes();
    let search_from = if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        2
    } else {
        0
    };
    let sep = search_from + trimmed[search_from..].find(":/")?;
    let host = trimmed[..sep].trim();
    if host.is_empty() {
        return None;
    }
    let rest = &trimmed[sep + 1..];
    let (dest_raw, mode) = rest.split_once(':').unwrap_or((rest, ""));
    let dest = dest_raw.trim_end_matches('/');
    if dest.is_empty() {
        return None;
    }
    let writable = !mode
        .split(',')
        .any(|opt| opt.trim().eq_ignore_ascii_case("ro"));
    Some((host_path_key(host), dest.to_owned(), writable))
}

pub(crate) fn requested_volumes_map(volumes: &[String]) -> HashMap<(String, String), bool> {
    let mut requested = HashMap::new();
    for spec in volumes {
        if let Some((host_key, dest, writable)) = parse_volume_spec(spec) {
            let entry = requested.entry((host_key, dest)).or_insert(false);
            *entry |= writable;
        }
    }
    requested
}

fn host_spellings(source: &str) -> Option<Vec<String>> {
    if UNMAPPABLE_PREFIXES.iter().any(|p| source.starts_with(p)) {
        return None;
    }
    let mut spellings = vec![source.to_owned()];
    for prefix in DESKTOP_DRIVE_PREFIXES {
        if let Some(after) = source.strip_prefix(prefix) {
            spellings.push(format!("/{after}"));
            let (drive, tail) = after.split_once('/').unwrap_or((after, ""));
            if drive.len() == 1 && drive.bytes().all(|b| b.is_ascii_alphabetic()) {
                spellings.push(format!("{}:/{tail}", drive.to_ascii_uppercase()));
            }
        }
    }
    Some(spellings)
}

fn is_explicitly_requested(
    spellings: &[String],
    destination: &str,
    writable: bool,
    requested: &HashMap<(String, String), bool>,
) -> bool {
    spellings.iter().any(
        |s| match requested.get(&(host_path_key(s), destination.to_owned())) {
            Some(true) => true,
            Some(false) => !writable,
            None => false,
        },
    )
}

fn check_single_mount(
    mount: &serde_json::Value,
    targets: &[&str],
    requested: &HashMap<(String, String), bool>,
) -> Option<String> {
    if mount.get("Type").and_then(serde_json::Value::as_str) != Some("bind") {
        return None;
    }
    let destination = mount
        .get("Destination")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("")
        .trim_end_matches('/');
    if !targets.contains(&destination) {
        return None;
    }
    let source = mount
        .get("Source")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("");
    let Some(spellings) = (!source.is_empty())
        .then(|| host_spellings(source))
        .flatten()
    else {
        return Some(format!(
            "its {destination} source {source:?} cannot be mapped to a host path"
        ));
    };
    let writable = mount.get("RW").and_then(serde_json::Value::as_bool) != Some(false);
    if is_explicitly_requested(&spellings, destination, writable, requested) {
        return None;
    }
    for spelling in &spellings {
        if let Some(reason) = host_cwd_mount_refusal(Path::new(spelling)) {
            return Some(format!("it binds {source} at {destination}: {reason}"));
        }
    }
    None
}

/// Why an existing container must not be reused given `docker inspect --format '{{json .Mounts}}'`
/// output `mounts_json`, or `None` when all binds at `targets` pass the mount guard.
pub(crate) fn cwd_bind_refusal(
    mounts_json: Option<&str>,
    targets: &[&str],
    requested: &HashMap<(String, String), bool>,
) -> Option<String> {
    let parsed = mounts_json.and_then(|raw| serde_json::from_str::<serde_json::Value>(raw).ok());
    let Some(mounts) = parsed.as_ref().and_then(serde_json::Value::as_array) else {
        return Some("its mounts could not be read".to_owned());
    };
    if !mounts.iter().all(serde_json::Value::is_object) {
        return Some("its mounts could not be read".to_owned());
    }
    for mount in mounts {
        if let Some(reason) = check_single_mount(mount, targets, requested) {
            return Some(reason);
        }
    }
    None
}
