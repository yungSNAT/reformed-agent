//! Symlink-safe, bounded static security scanner for plugin directories.
//!
//! Threat model: assumes a stable checkout under trusted parent directories.
//! `symlink_metadata` followed by path-based `open` (with `O_NOFOLLOW | O_NONBLOCK`
//! on Unix and post-open metadata re-checks) closes static link traversal and
//! special-file hazards, but cannot prevent concurrent substitution by a local
//! attacker with write access to the tree.

use std::borrow::Cow;
use std::fs::{Metadata, OpenOptions};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use regex::Regex;

/// Default inclusive per-file (1 MiB) and aggregate (16 MiB) byte limits.
pub(super) const DEFAULT_SCAN_LIMITS: ScanLimits = ScanLimits {
    max_file_bytes: 1024 * 1024,
    max_total_bytes: 16 * 1024 * 1024,
};

#[derive(Debug, Clone, Copy)]
pub(super) struct ScanLimits {
    pub(super) max_file_bytes: u64,
    pub(super) max_total_bytes: u64,
}

#[derive(Debug, Default)]
pub(super) struct ScanBudget {
    pub(super) used_bytes: u64,
    pub(super) overflowed: bool,
}

#[derive(Debug, Default)]
pub(super) struct ScanOutcome {
    pub(super) warnings: Vec<String>,
    pub(super) hard_block: bool,
}

#[derive(Debug)]
pub(super) enum ReadBoundedStatus {
    Complete(Vec<u8>),
    FileTooLarge {
        bytes_read: u64,
    },
    TotalBudgetExceeded {
        bytes_read: u64,
    },
    IoError {
        bytes_read: u64,
        err: std::io::Error,
    },
}

struct CompiledRule {
    regex: Regex,
    label: &'static str,
    hard_block: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum EntryKind {
    LinkOrReparse,
    Dir,
    RegularFile(u64),
    Other,
}

pub(super) struct ScanState {
    pub(super) limits: ScanLimits,
    pub(super) budget: ScanBudget,
    pub(super) outcome: ScanOutcome,
}

impl ScanState {
    pub(super) fn new(limits: ScanLimits) -> Self {
        Self {
            limits,
            budget: ScanBudget::default(),
            outcome: ScanOutcome::default(),
        }
    }

    fn finish(mut self) -> (Vec<String>, bool) {
        self.outcome.warnings.sort();
        self.outcome.warnings.dedup();
        (self.outcome.warnings, self.outcome.hard_block)
    }
}

fn manifest_curl_sh_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)curl\s+[^|\n]*\|\s*(ba)?sh").expect("valid manifest curl|sh regex")
    })
}

fn script_ext_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)\.(sh|bash|zsh|py|rb|ps1|fish)$").expect("valid plugin extension regex")
    })
}

fn script_rules() -> &'static [CompiledRule] {
    static RULES: OnceLock<Vec<CompiledRule>> = OnceLock::new();
    RULES.get_or_init(|| {
        let specs: &[(&str, &'static str, bool)] = &[
            (
                r"(?i)\bcurl\s+[^|\n]*\|\s*(ba)?sh",
                "curl piped to shell",
                true,
            ),
            (
                r"(?i)\bwget\s+[^|\n]*\|\s*(ba)?sh",
                "wget piped to shell",
                true,
            ),
            (r"(?i)\beval\s*\(", "eval(", false),
            (r"(?i)\bexec\s*\(", "exec(", false),
            (
                r"(?i)(base64[._-]?decode|atob)\s*\(",
                "base64 decode",
                false,
            ),
            (r"(?i)\brm\s+-rf\s+/", "rm -rf on absolute path", false),
        ];
        specs
            .iter()
            .map(|(pat, label, hard_block)| CompiledRule {
                regex: Regex::new(pat).expect("valid plugin security rule regex"),
                label,
                hard_block: *hard_block,
            })
            .collect()
    })
}

fn is_link_or_reparse(meta: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        meta.file_type().is_symlink()
            || (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
    }
    #[cfg(not(windows))]
    {
        meta.file_type().is_symlink()
    }
}

fn classify_metadata(meta: &Metadata) -> EntryKind {
    if is_link_or_reparse(meta) {
        EntryKind::LinkOrReparse
    } else if meta.file_type().is_dir() {
        EntryKind::Dir
    } else if meta.file_type().is_file() {
        EntryKind::RegularFile(meta.len())
    } else {
        EntryKind::Other
    }
}

fn is_pruned_dir_name(name: &std::ffi::OsStr) -> bool {
    name == ".git" || name == "target" || name == "node_modules"
}

fn rel_display(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .display()
        .to_string()
}

pub(super) fn check_opened_regular(meta: &Metadata) -> std::io::Result<()> {
    if is_link_or_reparse(meta) || !meta.file_type().is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "not a regular file",
        ));
    }
    Ok(())
}

fn open_regular_nofollow(path: &Path) -> std::io::Result<std::fs::File> {
    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = opts.open(path)?;
    check_opened_regular(&file.metadata()?)?;
    Ok(file)
}

pub(super) fn read_bounded(
    reader: &mut impl Read,
    max_file_bytes: u64,
    remaining: u64,
) -> ReadBoundedStatus {
    let cap = max_file_bytes.min(remaining);
    let mut limited = reader.take(cap.saturating_add(1));
    let mut buf = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        match limited.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(err) => {
                return ReadBoundedStatus::IoError {
                    bytes_read: buf.len() as u64,
                    err,
                };
            }
        }
    }
    let bytes_read = buf.len() as u64;
    if bytes_read > remaining {
        ReadBoundedStatus::TotalBudgetExceeded { bytes_read }
    } else if bytes_read > max_file_bytes {
        ReadBoundedStatus::FileTooLarge { bytes_read }
    } else {
        ReadBoundedStatus::Complete(buf)
    }
}

pub(super) fn read_stream_with_budget(
    rel: &str,
    reader: &mut impl Read,
    state: &mut ScanState,
) -> Option<Vec<u8>> {
    let remaining = state
        .limits
        .max_total_bytes
        .saturating_sub(state.budget.used_bytes);
    match read_bounded(reader, state.limits.max_file_bytes, remaining) {
        ReadBoundedStatus::Complete(bytes) => {
            state.budget.used_bytes = state.budget.used_bytes.saturating_add(bytes.len() as u64);
            Some(bytes)
        }
        ReadBoundedStatus::FileTooLarge { bytes_read } => {
            state.budget.used_bytes = state.budget.used_bytes.saturating_add(bytes_read);
            state.outcome.warnings.push(format!(
                "{rel}: skipped file exceeding {} byte limit (read >{} bytes)",
                state.limits.max_file_bytes, state.limits.max_file_bytes
            ));
            None
        }
        ReadBoundedStatus::TotalBudgetExceeded { bytes_read } => {
            state.budget.used_bytes = state.budget.used_bytes.saturating_add(bytes_read);
            state.budget.overflowed = true;
            state.outcome.warnings.push(format!(
                "{rel}: scan stopped — aggregate {} byte limit exceeded",
                state.limits.max_total_bytes
            ));
            None
        }
        ReadBoundedStatus::IoError { bytes_read, err } => {
            state.budget.used_bytes = state.budget.used_bytes.saturating_add(bytes_read);
            state
                .outcome
                .warnings
                .push(format!("{rel}: read error ({err})"));
            None
        }
    }
}

fn read_file_checked(
    rel: &str,
    path: &Path,
    meta_len: u64,
    state: &mut ScanState,
) -> Option<Vec<u8>> {
    if meta_len > state.limits.max_file_bytes {
        state.outcome.warnings.push(format!(
            "{rel}: skipped file exceeding {} byte limit ({meta_len} bytes)",
            state.limits.max_file_bytes
        ));
        return None;
    }
    let remaining = state
        .limits
        .max_total_bytes
        .saturating_sub(state.budget.used_bytes);
    if meta_len > remaining {
        state.budget.overflowed = true;
        state.outcome.warnings.push(format!(
            "{rel}: scan stopped — aggregate {} byte limit exceeded",
            state.limits.max_total_bytes
        ));
        return None;
    }
    let mut file = match open_regular_nofollow(path) {
        Ok(file) => file,
        Err(err) => {
            state
                .outcome
                .warnings
                .push(format!("{rel}: read error ({err})"));
            return None;
        }
    };
    read_stream_with_budget(rel, &mut file, state)
}

fn decode_bounded_text<'a>(rel: &str, bytes: &'a [u8], warnings: &mut Vec<String>) -> Cow<'a, str> {
    let has_nul = bytes.contains(&0);
    let (text, invalid_utf8) = match std::str::from_utf8(bytes) {
        Ok(valid) => (Cow::Borrowed(valid), false),
        Err(_) => (String::from_utf8_lossy(bytes), true),
    };
    if invalid_utf8 || has_nul {
        warnings.push(format!(
            "{rel}: contains binary or non-UTF-8 bytes (scanned lossily)"
        ));
    }
    text
}

fn scan_manifest_text(text: &str, outcome: &mut ScanOutcome) {
    if text.contains("post_install") || text.contains("postInstall") {
        outcome.warnings.push(
            "plugin.yaml declares post_install / postInstall — review before running the plugin"
                .into(),
        );
    }
    if manifest_curl_sh_regex().is_match(text) {
        outcome
            .warnings
            .push("plugin.yaml references curl|sh style install — high risk".into());
        outcome.hard_block = true;
    }
}

pub(super) fn scan_manifest_with_meta(
    path: &Path,
    meta: std::io::Result<Metadata>,
    state: &mut ScanState,
) {
    let meta = match meta {
        Ok(meta) => meta,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return,
        Err(err) => {
            state
                .outcome
                .warnings
                .push(format!("plugin.yaml: cannot be inspected ({err})"));
            return;
        }
    };
    let meta_len = match classify_metadata(&meta) {
        EntryKind::LinkOrReparse => {
            state
                .outcome
                .warnings
                .push("plugin.yaml: skipped symlink or reparse point".into());
            return;
        }
        EntryKind::RegularFile(len) => len,
        EntryKind::Dir | EntryKind::Other => {
            state
                .outcome
                .warnings
                .push("plugin.yaml: skipped non-regular manifest".into());
            return;
        }
    };
    let Some(bytes) = read_file_checked("plugin.yaml", path, meta_len, state) else {
        return;
    };
    let text = decode_bounded_text("plugin.yaml", &bytes, &mut state.outcome.warnings);
    scan_manifest_text(&text, &mut state.outcome);
}

pub(super) fn collect_dir_entries(
    root: &Path,
    dir: &Path,
    entries: std::io::Result<impl Iterator<Item = std::io::Result<PathBuf>>>,
    warnings: &mut Vec<String>,
) -> Vec<PathBuf> {
    let dir_label = if dir == root {
        "root".to_string()
    } else {
        rel_display(root, dir)
    };
    let iter = match entries {
        Ok(iter) => iter,
        Err(err) => {
            warnings.push(format!("{dir_label}: directory cannot be read ({err})"));
            return Vec::new();
        }
    };
    let mut paths = Vec::new();
    for entry in iter {
        match entry {
            Ok(path) => paths.push(path),
            Err(err) => warnings.push(format!("{dir_label}: directory entry error ({err})")),
        }
    }
    paths.sort();
    paths
}

pub(super) fn inspect_entry_meta(
    rel: &str,
    meta: std::io::Result<Metadata>,
    warnings: &mut Vec<String>,
) -> Option<EntryKind> {
    match meta {
        Ok(meta) => Some(classify_metadata(&meta)),
        Err(err) => {
            warnings.push(format!("{rel}: entry cannot be inspected ({err})"));
            None
        }
    }
}

fn walk_dir(
    root: &Path,
    dir: &Path,
    scripts: &mut Vec<(String, PathBuf, u64)>,
    warnings: &mut Vec<String>,
) {
    let entries = std::fs::read_dir(dir).map(|rd| rd.map(|e| e.map(|d| d.path())));
    for path in collect_dir_entries(root, dir, entries, warnings) {
        let name = path.file_name().unwrap_or_default();
        if dir == root && name == "plugin.yaml" {
            continue;
        }
        let rel = rel_display(root, &path);
        if let Some(kind) = inspect_entry_meta(&rel, std::fs::symlink_metadata(&path), warnings) {
            match kind {
                EntryKind::LinkOrReparse => {
                    warnings.push(format!("{rel}: skipped symlink or reparse point"));
                }
                EntryKind::Dir => {
                    if !is_pruned_dir_name(name) {
                        walk_dir(root, &path, scripts, warnings);
                    }
                }
                EntryKind::RegularFile(len) => {
                    let name_str = name.to_string_lossy();
                    if name != ".DS_Store" && script_ext_regex().is_match(&name_str) {
                        scripts.push((rel, path, len));
                    }
                }
                EntryKind::Other => {
                    warnings.push(format!("{rel}: skipped non-regular file"));
                }
            }
        }
    }
}

fn scan_script(rel: &str, path: &Path, meta_len: u64, state: &mut ScanState) {
    let Some(bytes) = read_file_checked(rel, path, meta_len, state) else {
        return;
    };
    let text = decode_bounded_text(rel, &bytes, &mut state.outcome.warnings);
    for rule in script_rules() {
        if rule.regex.is_match(&text) {
            state
                .outcome
                .warnings
                .push(format!("{rel}: {}", rule.label));
            if rule.hard_block {
                state.outcome.hard_block = true;
            }
        }
    }
}

fn validate_root_dir(root: &Path, warnings: &mut Vec<String>) -> bool {
    let root_meta = match std::fs::symlink_metadata(root) {
        Ok(meta) => meta,
        Err(err) => {
            warnings.push(format!("root cannot be inspected: {err}"));
            return false;
        }
    };
    match classify_metadata(&root_meta) {
        EntryKind::Dir => true,
        EntryKind::LinkOrReparse => {
            warnings.push("root skipped: symlink or reparse point".into());
            false
        }
        EntryKind::RegularFile(_) | EntryKind::Other => {
            warnings.push("root skipped: not a directory".into());
            false
        }
    }
}

pub(super) fn inspect_plugin_install_with_limits(
    root: &Path,
    limits: ScanLimits,
) -> (Vec<String>, bool) {
    let mut state = ScanState::new(limits);
    if !validate_root_dir(root, &mut state.outcome.warnings) {
        return state.finish();
    }

    let manifest = root.join("plugin.yaml");
    scan_manifest_with_meta(&manifest, std::fs::symlink_metadata(&manifest), &mut state);
    if state.budget.overflowed {
        return state.finish();
    }

    let mut scripts = Vec::new();
    walk_dir(root, root, &mut scripts, &mut state.outcome.warnings);
    scripts.sort_by(|a, b| a.0.cmp(&b.0));

    for (rel, path, len) in scripts {
        if state.budget.overflowed {
            break;
        }
        scan_script(&rel, &path, len, &mut state);
    }

    state.finish()
}

pub(super) fn inspect_plugin_install(root: &Path) -> (Vec<String>, bool) {
    inspect_plugin_install_with_limits(root, DEFAULT_SCAN_LIMITS)
}
