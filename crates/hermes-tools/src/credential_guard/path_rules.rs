// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Path classification, normalisation and pseudo-filesystem rules for
//! [`super::CredentialGuard`].

use std::path::{Component, Path, PathBuf};

/// File name patterns that indicate credential / secret files.
/// Matched case-insensitively against the file name (not the full path).
const PROTECTED_FILE_NAMES: &[&str] = &[
    ".env",
    ".env.local",
    ".env.production",
    ".env.development",
    ".env.staging",
    ".env.test",
    "credentials",
    "credentials.json",
    "secrets",
    "secrets.json",
    "secrets.yaml",
    "secrets.yml",
    "secret_key",
    "service-account",
    "service_account.json",
    "service-account.json",
    "gcloud-service-key.json",
    "id_rsa",
    "id_ed25519",
    "id_ecdsa",
    "id_dsa",
    ".pem",
    ".key",
    ".p12",
    ".pfx",
    ".jks",
    ".keystore",
    ".pub", // SSH public keys — still sensitive in some contexts
];

/// Directory names that are always protected.
const PROTECTED_DIR_NAMES: &[&str] = &[".ssh", ".gnupg", ".aws", ".config/gcloud", ".kube"];

pub(super) const WRITE_DENY_EXACT_ABSOLUTE: &[&str] = &[
    "/etc/hosts",
    "/etc/shadow",
    "/etc/passwd",
    "/etc/sudoers",
    "/private/etc/hosts",
    "/private/etc/passwd",
    "/private/etc/shadow",
    "/private/etc/sudoers",
];

pub(super) const WRITE_DENY_PREFIX_ABSOLUTE: &[&str] = &[
    "/boot",
    "/etc/sudoers.d",
    "/etc/systemd",
    "/private/etc/ssh",
    "/private/etc/sudoers.d",
    "/private/var",
];

/// macOS temporary directories. `$TMPDIR` is under `/var/folders` and the
/// shared one is `/var/tmp`; `/var` is a symlink into `/private/var`, so the
/// resolved form of every temporary path would otherwise hit the
/// `/private/var` deny.
pub(super) const WRITE_ALLOW_UNDER_DENIED_PREFIX: &[&str] =
    &["/private/var/folders", "/private/var/tmp"];

/// Device and kernel pseudo-filesystems: a write there drives a device or the
/// kernel rather than storing a file. Compared by `store_key`, so a case
/// spelling cannot step around them.
const WRITE_DENY_PSEUDO_FS: &[&str] = &["/dev", "/proc", "/sys"];

/// Ordinary tmpfs scratch under `/dev`. Compared exactly, as folding case
/// would widen an exemption; a link in it is judged by where it leads.
const WRITE_ALLOW_PSEUDO_FS: &str = "/dev/shm";

pub(super) const WRITE_DENY_HOME_EXACT: &[&str] = &[
    ".netrc",
    ".bashrc",
    ".zshrc",
    ".profile",
    ".bash_profile",
    ".zprofile",
    ".npmrc",
    ".pypirc",
    ".pgpass",
];

/// Git's global configuration. A `url.<base>.insteadOf` or `core.sshCommand` planted here
/// steers every clone, the plugin installer's included, and can run a command. Matched as
/// stores are; Git's other files in `.config/git` stay writable.
pub(super) const HOME_GIT_CONFIGS: &[&str] = &[".gitconfig", ".config/git/config"];

/// Memory plugin configs under each profile's Hermes home, matched as
/// `HOME_TOKEN_SOURCES` are. The plugins and `hermes memory setup` write them
/// without the file tools.
pub(super) const HERMES_HOME_TOKEN_SOURCES: &[&str] = &[
    "honcho.json",
    "hindsight/config.json",
    "openviking.json",
    "mem0.json",
    "supermemory.json",
    "contextlattice.json",
];

/// Credential stores under each profile's Hermes home, each denied with
/// everything below it: provider keys (`.env`); the Nous OAuth token
/// (`auth.json`); the token store, credential pool, provenance key and Gemini
/// OAuth file (`auth/`); MCP server tokens (`mcp_auth.json`) and the skills
/// hub token (`hub_token`). A store, or a file in `auth/`, that links
/// elsewhere is denied where it points, too. `config.yaml` stays writable, as
/// upstream keeps its control files (upstream #45947), whilst
/// `security.tool_guard` inside agent configs is guarded by `config_guard`.
/// The plugin provenance record (and its lock), cron directory and webhook
/// stores are denied too: file tools must not re-pin a plugin, rewrite jobs or
/// redirect cron completions.
pub(super) const WRITE_DENY_HERMES_HOME_PREFIX: &[&str] = &[
    ".env",
    "auth.json",
    "auth",
    "mcp_auth.json",
    "mcp-tokens",
    "hub_token",
    "plugin-provenance.json",
    "plugin-provenance.json.lock",
    "webhooks.json",
    "webhook_subscriptions.json",
    "cron",
];

/// A key for comparing a path with a store: each component folded to lower
/// case and cut at its first `:`, so the spellings that a case-insensitive
/// file system (Windows, macOS) or an NTFS stream suffix (`::$DATA`,
/// `:name`) give the same file match. On a case-sensitive file system this
/// also denies the few names that differ from a store only in case.
pub(super) fn store_key(path: &Path) -> PathBuf {
    path.components()
        .map(|component| match component {
            Component::Normal(name) => {
                // Upper then lower case folds the forms APFS folds,
                // such as the long s.
                let name: String = name
                    .to_string_lossy()
                    .chars()
                    .flat_map(char::to_uppercase)
                    .flat_map(char::to_lowercase)
                    .collect();
                match name.split(':').next() {
                    Some(stem) if !stem.is_empty() => stem.to_string(),
                    _ => name,
                }
                .into()
            }
            other => other.as_os_str().to_ascii_lowercase(),
        })
        .collect()
}

/// Whether the write to `path` lands under `/dev`, `/proc` or `/sys`, as
/// written or as its links resolve, for a refusal that names the reason. A
/// path that cannot be judged is left to `is_write_denied`, which refuses it.
pub(super) fn is_pseudo_fs_write(path: &Path) -> bool {
    super::local_write_path(path)
        .and_then(|path| path_forms(&path))
        .is_some_and(|forms| forms.iter().any(|form| is_pseudo_fs_form(form)))
}

pub(super) fn is_pseudo_fs_form(form: &Path) -> bool {
    #[cfg(windows)]
    if is_windows_device_form(form) {
        return true;
    }
    let key = store_key(form);
    WRITE_DENY_PSEUDO_FS
        .iter()
        .any(|root| key.starts_with(store_key(Path::new(root))))
        && !form.starts_with(WRITE_ALLOW_PSEUDO_FS)
}

/// Windows device namespaces (`\\.\...`, `\\?\GLOBALROOT\...`, and other
/// non-disk/non-UNC `\\?\` namespaces) and reserved DOS device names (`CON`,
/// `PRN`, `AUX`, `NUL`, `CONIN$`, `CONOUT$`, `COM1`..`9`, `LPT1`..`9`, with
/// any case, extension or NTFS stream suffix).
#[cfg(any(windows, test))]
pub(super) fn is_windows_device_form(form: &Path) -> bool {
    let raw = form.to_string_lossy().replace('/', "\\");
    if raw.starts_with(r"\\.\") || raw == r"\\." || raw == r"\\?" {
        return true;
    }
    if let Some(rest) = raw.strip_prefix(r"\\?\") {
        let bytes = rest.as_bytes();
        let is_disk = bytes.len() >= 2
            && bytes[0].is_ascii_alphabetic()
            && bytes[1] == b':'
            && (bytes.len() == 2 || bytes[2] == b'\\');
        let is_unc = bytes
            .get(..4)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case(b"UNC\\"));
        if !is_disk && !is_unc {
            return true;
        }
    }
    raw.split('\\').any(is_dos_device_name)
}

#[cfg(any(windows, test))]
fn is_dos_device_name(component: &str) -> bool {
    let without_stream = component.split(':').next().unwrap_or(component);
    let stem = without_stream
        .split('.')
        .next()
        .unwrap_or(without_stream)
        .trim_end_matches(' ');
    if matches!(
        stem.to_ascii_uppercase().as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) {
        return true;
    }
    let mut chars = stem.chars();
    let prefix: String = chars.by_ref().take(3).collect();
    matches!(prefix.to_ascii_uppercase().as_str(), "COM" | "LPT")
        && matches!(
            (chars.next(), chars.next()),
            (Some('1'..='9' | '\u{00B9}' | '\u{00B2}' | '\u{00B3}'), None)
        )
}

/// The account's profile folder, and the home selected by `HOME`, else
/// `USERPROFILE`, when that is another folder. The local backend expands `~`
/// with the selected home and account files resolve under it, whilst on
/// Windows the profile folder ignores both variables: both stay protected.
pub(super) fn account_homes() -> (Option<PathBuf>, Option<PathBuf>) {
    let account = dirs::home_dir();
    let selected =
        hermes_config::paths::env_home_dir().filter(|home| Some(home) != account.as_ref());
    (account, selected)
}

/// `path` with a leading `~` or `~/` expanded once to `home`, as the local
/// backend does. None for a `~user` path: the backend expands it to that
/// account's home, which this guard does not look up, so it cannot be judged.
/// Other names after `~` are not user names, and the backend keeps them as
/// written.
pub(super) fn expand_home(path: &Path, home: Option<&Path>) -> Option<PathBuf> {
    let raw = path.to_string_lossy();
    if raw == "~" {
        return Some(home.unwrap_or(path).to_path_buf());
    }
    if let Some(rest) = raw.strip_prefix("~/") {
        if let Some(home) = home {
            return Some(home.join(rest.trim_start_matches('/')));
        }
    }
    let is_tilde_user = raw.strip_prefix('~').is_some_and(|rest| {
        let user = rest.split('/').next().unwrap_or_default();
        !user.is_empty()
            && user
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-'))
    });
    (!is_tilde_user).then(|| path.to_path_buf())
}

/// `path` with `.` and `..` folded and repeated separators dropped, without
/// touching the filesystem.
pub(super) fn fold_dots(path: &Path) -> PathBuf {
    let mut folded = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                folded.pop();
            }
            other => folded.push(other),
        }
    }
    folded
}

/// `path` as the write walks it: each component that exists is resolved
/// through its symlinks before the next is added, and `..` steps up from that
/// resolved place. A missing component is kept as written, since the write
/// creates it as a plain directory. None when a component is a symlink that
/// does not resolve, dangling or through a directory the write has yet to
/// create: its target cannot be judged before it exists.
pub(super) fn resolve_components(path: &Path) -> Option<PathBuf> {
    let mut resolved = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                resolved.pop();
            }
            other => {
                resolved.push(other);
                match resolved.canonicalize() {
                    Ok(real) => resolved = real,
                    Err(_)
                        if resolved
                            .symlink_metadata()
                            .is_ok_and(|meta| meta.file_type().is_symlink()) =>
                    {
                        return None;
                    }
                    Err(_) => {}
                }
            }
        }
    }
    Some(resolved)
}

/// The 2 forms of `path` the guard judges: as written (made absolute and
/// folded) and as the filesystem resolves it. Path text and symlinks can then
/// not step around a rule. None when the path cannot be resolved.
pub(super) fn path_forms(path: &Path) -> Option<[PathBuf; 2]> {
    let absolute = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    Some([fold_dots(&absolute), resolve_components(&absolute)?])
}

/// `path_forms` for a path a rule names (a home, the Hermes `.env` or the safe
/// root), which is taken as written when it cannot be resolved: a write that
/// walks through it is refused anyway.
pub(super) fn root_forms(root: &Path) -> [PathBuf; 2] {
    path_forms(root).unwrap_or_else(|| {
        let absolute = std::path::absolute(root).unwrap_or_else(|_| root.to_path_buf());
        let folded = fold_dots(&absolute);
        [folded.clone(), folded]
    })
}

fn has_protected_dir(path: &Path) -> bool {
    let path_str = path.to_string_lossy();
    path.components().any(|component| {
        let Component::Normal(os_str) = component else {
            return false;
        };
        os_str.to_str().is_some_and(|s| {
            let lower = s.to_lowercase();
            PROTECTED_DIR_NAMES
                .iter()
                .any(|&dir| lower == dir || path_str.contains(&format!("/{dir}/")))
        })
    })
}

fn has_protected_file_name(path: &Path, extra: &[String]) -> bool {
    path.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|name| {
            let lower = name.to_lowercase();
            if PROTECTED_FILE_NAMES.contains(&lower.as_str()) {
                return true;
            }
            if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
                let ext_lower = ext.to_lowercase();
                if PROTECTED_FILE_NAMES
                    .iter()
                    .any(|&p| p.starts_with('.') && ext_lower == p[1..])
                {
                    return true;
                }
            }
            lower.contains("credential")
                || lower.contains("secret")
                || lower.contains("private_key")
                || extra.contains(&lower)
        })
}

pub(super) fn is_protected_file_with_extra(path: &Path, extra: &[String]) -> bool {
    has_protected_dir(path) || has_protected_file_name(path, extra)
}
