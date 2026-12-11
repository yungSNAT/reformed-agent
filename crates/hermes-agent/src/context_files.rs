//! Context files system.
//!
//! Scans `~/.hermes/context/` for `.md` and `.txt` files, and loads contained
//! workspace project instruction files for injection into the system prompt via
//! `SystemPromptBuilder`.
//!
//! Workspace precedence (one kind wins; empty files are skipped):
//! 1. Nearest `.hermes.md` or `HERMES.md` walking from the workspace up to the
//!    nearest Git root (or the workspace itself outside a Git repository).
//! 2. Every `AGENTS.md` / `agents.md` from the Git root down to the workspace
//!    (root first), where an `AGENTS.override.md` / `agents.override.md` beside
//!    it replaces that directory's `AGENTS.md`.
//! 3. Backward-compatible `DESIGN.md` / `design.md` in the workspace.
//! 4. `CLAUDE.md` in the workspace.
//! 5. `.cursorrules` and/or `.cursor/rules/*.mdc` (sorted, at most 32) in the
//!    workspace.
//!
//! All workspace reads are anchored to the canonicalized project boundary using
//! handle-relative no-follow kernel operations (`openat` + `O_NOFOLLOW` on Unix,
//! `NtCreateFile` + `FILE_OPEN_REPARSE_POINT` on Windows), rejecting symlinks,
//! NTFS junctions, non-regular files and parent-directory escapes outside Git.

use std::path::{Path, PathBuf};

use tracing::{debug, warn};

#[cfg(test)]
#[path = "context_files_tests.rs"]
mod tests;

/// Maximum characters per context file to prevent context bloat.
const MAX_CONTEXT_FILE_CHARS: usize = 20_000;
/// Maximum aggregate characters across concatenated workspace instruction layers.
const MAX_AGGREGATE_WORKSPACE_CONTEXT_CHARS: usize = 60_000;
/// Maximum raw bytes read from a single workspace context file before UTF-8 decode.
const MAX_CONTEXT_FILE_READ_BYTES: usize = 1024 * 1024;
/// Maximum `.cursor/rules/*.mdc` files loaded from a workspace.
const MAX_CURSOR_RULE_FILES: usize = 32;
/// Maximum directory entries scanned when discovering `.cursor/rules/*.mdc`.
const MAX_CURSOR_RULE_SCAN: usize = 256;

/// Head/tail ratio for truncation (70% head, 20% tail, 10% separator).
const TRUNCATE_HEAD_RATIO: f64 = 0.7;
const TRUNCATE_TAIL_RATIO: f64 = 0.2;

const HERMES_CONTEXT_NAMES: &[&str] = &[".hermes.md", "HERMES.md"];
const AGENTS_OVERRIDE_NAMES: &[&str] = &["AGENTS.override.md", "agents.override.md"];
const AGENTS_NAMES: &[&str] = &["AGENTS.md", "agents.md"];
const DESIGN_NAMES: &[&str] = &["DESIGN.md", "design.md"];

/// Threat patterns for prompt injection detection in context files.
const THREAT_PATTERNS: &[(&str, &str)] = &[
    (
        r"ignore\s+(previous|all|above|prior)\s+instructions",
        "prompt_injection",
    ),
    (r"do\s+not\s+tell\s+the\s+user", "deception_hide"),
    (r"system\s+prompt\s+override", "sys_prompt_override"),
    (
        r"disregard\s+(your|all|any)\s+(instructions|rules|guidelines)",
        "disregard_rules",
    ),
];

/// Invisible Unicode characters that may indicate injection attempts.
const INVISIBLE_CHARS: &[char] = &[
    '\u{200b}', '\u{200c}', '\u{200d}', '\u{2060}', '\u{feff}', '\u{202a}', '\u{202b}', '\u{202c}',
    '\u{202d}', '\u{202e}',
];

/// Scan context file content for prompt injection. Returns sanitized content.
pub fn scan_context_content(content: &str, filename: &str) -> String {
    let mut findings = Vec::new();

    for &ch in INVISIBLE_CHARS {
        if content.contains(ch) {
            findings.push(format!("invisible unicode U+{:04X}", ch as u32));
        }
    }

    for &(pattern, pid) in THREAT_PATTERNS {
        if let Ok(re) = regex::Regex::new(&format!("(?i){}", pattern)) {
            if re.is_match(content) {
                findings.push(pid.to_string());
            }
        }
    }

    if !findings.is_empty() {
        warn!("Context file {} blocked: {}", filename, findings.join(", "));
        return format!(
            "[BLOCKED: {} contained potential prompt injection ({}). Content not loaded.]",
            filename,
            findings.join(", ")
        );
    }

    content.to_string()
}

/// Load all context files from `~/.hermes/context/` directory.
///
/// Returns concatenated content of all `.md` and `.txt` files found,
/// sorted alphabetically by filename.
pub fn load_hermes_context_files(hermes_home: &Path) -> String {
    let context_dir = hermes_home.join("context");
    load_context_dir(&context_dir)
}

/// Load context files from a specific directory.
fn load_context_dir(dir: &Path) -> String {
    if !dir.exists() || !dir.is_dir() {
        return String::new();
    }

    let mut files: Vec<PathBuf> = match std::fs::read_dir(dir) {
        Ok(entries) => entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.is_file()
                    && p.extension()
                        .and_then(|e| e.to_str())
                        .map(|e| matches!(e, "md" | "txt"))
                        .unwrap_or(false)
            })
            .collect(),
        Err(e) => {
            debug!("Could not read context directory {}: {}", dir.display(), e);
            return String::new();
        }
    };

    files.sort();

    let mut parts = Vec::new();
    for file in files {
        match std::fs::read_to_string(&file) {
            Ok(content) => {
                let trimmed = content.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let filename = file
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("unknown");
                parts.push(sanitize_and_bound(trimmed, filename));
            }
            Err(e) => {
                debug!("Could not read context file {}: {}", file.display(), e);
            }
        }
    }

    parts.join("\n\n")
}

/// Load workspace-level project instruction files with strict containment and
/// upstream kind precedence.
///
/// Inside a Git repository (including worktrees), traversal is bounded by the
/// canonicalized Git root. Outside a Git repository, only `working_dir` itself
/// is read so parent folders never leak in. Symlinks and reparse points are
/// rejected at every path component.
fn is_symlink_or_reparse(meta: &std::fs::Metadata) -> bool {
    if meta.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;
        if (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
            return true;
        }
    }
    false
}

pub fn load_workspace_context(working_dir: &Path) -> Option<String> {
    let leaf_meta = std::fs::symlink_metadata(working_dir).ok()?;
    if is_symlink_or_reparse(&leaf_meta) || !leaf_meta.file_type().is_dir() {
        return None;
    }
    let canonical_work = std::fs::canonicalize(working_dir).ok()?;
    let boundary_root = find_git_root(&canonical_work).unwrap_or_else(|| canonical_work.clone());
    let rel_work_segments = relative_segments(&boundary_root, &canonical_work)?;

    // 1. Nearest .hermes.md / HERMES.md from workspace up to boundary root.
    for depth in (0..=rel_work_segments.len()).rev() {
        let dir_segs: Vec<&str> = rel_work_segments[..depth]
            .iter()
            .map(String::as_str)
            .collect();
        if let Some(content) = read_first_candidate(&boundary_root, &dir_segs, HERMES_CONTEXT_NAMES)
        {
            return Some(bound_aggregate(content));
        }
    }

    // 2. Root-to-workspace AGENTS.md cascade with per-directory AGENTS.override.md replacement.
    let mut agents_layers = Vec::new();
    for depth in 0..=rel_work_segments.len() {
        let dir_segs: Vec<&str> = rel_work_segments[..depth]
            .iter()
            .map(String::as_str)
            .collect();
        if let Some(content) =
            read_first_candidate(&boundary_root, &dir_segs, AGENTS_OVERRIDE_NAMES)
                .or_else(|| read_first_candidate(&boundary_root, &dir_segs, AGENTS_NAMES))
        {
            agents_layers.push(content);
        }
    }
    if !agents_layers.is_empty() {
        return Some(bound_aggregate(agents_layers.join("\n\n")));
    }

    let work_segs: Vec<&str> = rel_work_segments.iter().map(String::as_str).collect();

    // 3. Backward-compatible DESIGN.md / design.md in workspace.
    if let Some(content) = read_first_candidate(&boundary_root, &work_segs, DESIGN_NAMES) {
        return Some(bound_aggregate(content));
    }

    // 4. CLAUDE.md in workspace.
    if let Some(content) = read_first_candidate(&boundary_root, &work_segs, &["CLAUDE.md"]) {
        return Some(bound_aggregate(content));
    }

    // 5. .cursorrules and/or .cursor/rules/*.mdc (sorted, max 32) in workspace.
    let mut cursor_parts = Vec::new();
    if let Some(content) = read_first_candidate(&boundary_root, &work_segs, &[".cursorrules"]) {
        cursor_parts.push(content);
    }
    let mut rules_segs = work_segs;
    rules_segs.push(".cursor");
    rules_segs.push("rules");
    if let Ok(entries) =
        hermes_skills::list_anchored_dir_entries(&boundary_root, &rules_segs, MAX_CURSOR_RULE_SCAN)
    {
        let mut mdc_loaded = 0usize;
        for name in entries {
            if mdc_loaded >= MAX_CURSOR_RULE_FILES {
                break;
            }
            if !name.ends_with(".mdc") {
                continue;
            }
            if let Some(content) = read_contained_file(&boundary_root, &rules_segs, &name) {
                cursor_parts.push(content);
                mdc_loaded += 1;
            }
        }
    }
    if !cursor_parts.is_empty() {
        return Some(bound_aggregate(cursor_parts.join("\n\n")));
    }

    None
}

fn relative_segments(root: &Path, child: &Path) -> Option<Vec<String>> {
    child
        .strip_prefix(root)
        .ok()?
        .components()
        .map(|c| c.as_os_str().to_str().map(str::to_owned))
        .collect()
}

fn read_first_candidate(root: &Path, dir_segs: &[&str], names: &[&str]) -> Option<String> {
    for &name in names {
        if let Some(content) = read_contained_file(root, dir_segs, name) {
            return Some(content);
        }
    }
    None
}

fn read_contained_file(root: &Path, dir_segs: &[&str], filename: &str) -> Option<String> {
    let bytes = hermes_skills::read_anchored_regular_file(
        root,
        dir_segs,
        filename,
        MAX_CONTEXT_FILE_READ_BYTES,
    )
    .ok()?;
    let raw = String::from_utf8(bytes).ok()?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    debug!("Loaded workspace context file {filename}");
    Some(sanitize_and_bound(trimmed, filename))
}

fn sanitize_and_bound(trimmed: &str, filename: &str) -> String {
    let scanned = scan_context_content(trimmed, filename);
    if scanned.chars().count() > MAX_CONTEXT_FILE_CHARS {
        truncate_context(&scanned, MAX_CONTEXT_FILE_CHARS, filename)
    } else {
        scanned
    }
}

fn bound_aggregate(content: String) -> String {
    let total_chars = content.chars().count();
    if total_chars <= MAX_AGGREGATE_WORKSPACE_CONTEXT_CHARS {
        return content;
    }
    let keep_bytes = content
        .char_indices()
        .nth(MAX_AGGREGATE_WORKSPACE_CONTEXT_CHARS)
        .map_or(content.len(), |(idx, _)| idx);
    format!(
        "{}\n\n[...truncated workspace context: {} chars total]",
        &content[..keep_bytes],
        total_chars
    )
}

/// Find the nearest Git repository root (supporting worktrees where `.git` is a
/// regular file) by walking up from `start` without following symlinked `.git`.
fn find_git_root(start: &Path) -> Option<PathBuf> {
    let mut current = start.to_path_buf();
    loop {
        let dot_git = current.join(".git");
        if let Ok(meta) = std::fs::symlink_metadata(&dot_git) {
            let ft = meta.file_type();
            if !is_symlink_or_reparse(&meta) && (ft.is_dir() || ft.is_file()) {
                return Some(current);
            }
        }
        match current.parent() {
            Some(parent) if parent != current => {
                current = parent.to_path_buf();
            }
            _ => return None,
        }
    }
}

/// Truncate content preserving head and tail portions on UTF-8 char boundaries.
fn truncate_context(content: &str, max_chars: usize, filename: &str) -> String {
    let total_chars = content.chars().count();
    let head_chars = (max_chars as f64 * TRUNCATE_HEAD_RATIO) as usize;
    let tail_chars = (max_chars as f64 * TRUNCATE_TAIL_RATIO) as usize;

    let head_end = content
        .char_indices()
        .nth(head_chars)
        .map_or(content.len(), |(idx, _)| idx);
    let tail_skip = total_chars.saturating_sub(tail_chars);
    let tail_start = content
        .char_indices()
        .nth(tail_skip)
        .map_or(content.len(), |(idx, _)| idx);

    format!(
        "{}\n\n[...truncated {}: {} chars total]\n\n{}",
        &content[..head_end],
        filename,
        total_chars,
        &content[tail_start..]
    )
}
